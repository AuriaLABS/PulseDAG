
    #![allow(clippy::field_reassign_with_default)]

    use super::*;

    fn rejected_observation() -> crate::fuzz_dispatch::DispatchObservation {
        let known: HashSet<String> = ["a".repeat(64), "b".repeat(64)].into_iter().collect();
        let seen: HashSet<String> = ["block:x".to_string()].into_iter().collect();
        crate::fuzz_dispatch::DispatchObservation {
            decode_failed: false,
            chain_rejected: true,
            events: 0,
            queued_events_after: 0,
            queued_weight_after: 0,
            queued_events_drained: 0,
            queued_weight_drained: 0,
            known_blocks_before: known.clone(),
            known_blocks_after: known,
            seen_ids_before: seen.clone(),
            seen_ids_after: seen,
        }
    }

    #[test]
    fn dispatch_positive_controls_reach_their_handlers_on_a_fresh_state() {
        use crate::fuzz_dispatch::{check_invariants, seed_messages, DispatchHarness};
        const CHAIN: &str = "pulsedag-dispatch-test";
        let seeds = seed_messages(CHAIN);
        let kind = |seed: &Vec<u8>| -> String {
            serde_json::from_slice::<serde_json::Value>(seed).unwrap()["type"]
                .as_str()
                .unwrap()
                .to_string()
        };
        // Accepted same-chain messages must reach the daemon (one event) and
        // record their identity, each on a fresh state. An all-drop
        // regression in dispatch fails here.
        // (kind, known blocks added, seen ids added) as dispatched today.
        let expected: [(&str, usize, usize); 13] = [
            ("NewBlock", 1, 1),
            ("Block", 1, 1),
            ("BlockAnnounce", 0, 1),
            ("NewBlockHash", 0, 1),
            ("InvBlock", 2, 2),
            ("GetTips", 0, 0),
            ("Tips", 0, 0),
            ("GetBlockHeaders", 0, 0),
            ("GetHeaders", 0, 0),
            ("GetBlock", 0, 0),
            ("Headers", 1, 0),
            ("BlockHeaders", 0, 0),
            ("NewTransaction", 0, 1),
        ];
        let mut checked = 0;
        for seed in &seeds {
            let name = kind(seed);
            let Some(&(_, known_added, seen_added)) =
                expected.iter().find(|(kind, _, _)| *kind == name)
            else {
                continue;
            };
            let observation =
                DispatchHarness::default().dispatch(CHAIN, seed, Some("peerA"), Some("peerA"));
            check_invariants(&observation);
            assert!(
                !observation.decode_failed && !observation.chain_rejected,
                "{name}"
            );
            assert_eq!(observation.events, 1, "{name} did not reach the daemon");
            assert_eq!(
                observation.known_blocks_after.len() - observation.known_blocks_before.len(),
                known_added,
                "{name} known blocks"
            );
            assert_eq!(
                observation.seen_ids_after.len() - observation.seen_ids_before.len(),
                seen_added,
                "{name} seen ids"
            );
            checked += 1;
        }
        assert_eq!(checked, 13);
    }

    #[test]
    fn dispatch_checks_accept_an_untouched_rejection() {
        crate::fuzz_dispatch::check_foreign_chain(&rejected_observation());
    }

    #[test]
    #[should_panic(expected = "a rejected message changed known blocks")]
    fn dispatch_checks_catch_an_added_known_block_on_rejection() {
        let mut observation = rejected_observation();
        // A superset passes the subset rule, so only the exact-set rule for
        // rejected messages catches it.
        observation.known_blocks_after.insert("c".repeat(64));
        crate::fuzz_dispatch::check_invariants(&observation);
    }

    #[test]
    #[should_panic(expected = "dispatch removed or replaced known blocks")]
    fn dispatch_checks_catch_a_known_block_swap_with_equal_count() {
        let mut observation = rejected_observation();
        observation.chain_rejected = false;
        observation.known_blocks_after = ["a".repeat(64), "z".repeat(64)].into_iter().collect();
        assert_eq!(
            observation.known_blocks_after.len(),
            observation.known_blocks_before.len()
        );
        crate::fuzz_dispatch::check_invariants(&observation);
    }

    #[test]
    #[should_panic(expected = "a rejected message changed seen message ids")]
    fn dispatch_checks_catch_a_same_size_seen_id_replacement_on_foreign_chain() {
        let mut observation = rejected_observation();
        observation.seen_ids_after = ["block:y".to_string()].into_iter().collect();
        crate::fuzz_dispatch::check_foreign_chain(&observation);
    }

    #[test]
    #[should_panic(expected = "queue accounting not released after draining")]
    fn dispatch_checks_catch_unreleased_queue_accounting() {
        let mut observation = rejected_observation();
        observation.queued_weight_drained = 1;
        crate::fuzz_dispatch::check_invariants(&observation);
    }

    #[test]
    #[should_panic(expected = "failed to decode instead of being rejected for its chain")]
    fn dispatch_checks_distinguish_decode_failure_from_chain_rejection() {
        let mut observation = rejected_observation();
        observation.decode_failed = true;
        observation.chain_rejected = false;
        crate::fuzz_dispatch::check_foreign_chain(&observation);
    }

    #[test]
    fn dispatch_invariants_hold_for_mutated_and_random_wire_messages() {
        use crate::fuzz_dispatch::{
            check_foreign_chain, check_invariants, seed_messages, DispatchHarness,
        };
        const CHAIN: &str = "pulsedag-dispatch-test";
        let peers = [Some("peerA"), Some("peerB"), None];
        let seeds = seed_messages(CHAIN);
        assert_eq!(
            seeds.len(),
            17,
            "one seed per inbound kind plus BlockData variants"
        );
        let mut rng: u64 = 0x1622_d15b_a7c4_0001;
        let mut next = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let mut harness = DispatchHarness::default();
        let (mut decoded, mut failed) = (0usize, 0usize);
        // Every seed must decode and pass the invariants as is.
        let (mut seeds_with_events, mut seeds_adding_identity) = (0, 0);
        for seed in &seeds {
            let observation = harness.dispatch(CHAIN, seed, Some("peerA"), Some("peerA"));
            check_invariants(&observation);
            assert!(!observation.decode_failed, "seed failed to decode");
            assert!(
                !observation.chain_rejected,
                "own-chain seed rejected for its chain"
            );
            seeds_with_events += observation.events;
            if observation.known_blocks_after != observation.known_blocks_before
                || observation.seen_ids_after != observation.seen_ids_before
            {
                seeds_adding_identity += 1;
            }
            // The same message for another chain is ignored entirely.
            let foreign = String::from_utf8(seed.clone())
                .unwrap()
                .replace(CHAIN, "pulsedag-other-chain");
            let mut fresh = DispatchHarness::default();
            check_foreign_chain(&fresh.dispatch(
                CHAIN,
                foreign.as_bytes(),
                Some("peerA"),
                Some("peerA"),
            ));
        }
        // Positive controls: accepted messages do reach the daemon and do
        // change identity state, so the rejection checks are not vacuous.
        assert!(
            seeds_with_events >= 10,
            "only {seeds_with_events} seeds emitted events"
        );
        assert!(
            seeds_adding_identity >= 4,
            "only {seeds_adding_identity} seeds changed identity state"
        );
        for round in 0..6000u64 {
            let mut bytes = if round % 5 == 0 {
                (0..(next() % 512) as usize)
                    .map(|_| next() as u8)
                    .collect::<Vec<u8>>()
            } else {
                seeds[(next() % seeds.len() as u64) as usize].clone()
            };
            match next() % 4 {
                0 if !bytes.is_empty() => {
                    let cut = (next() % bytes.len() as u64) as usize;
                    bytes.truncate(cut);
                }
                1 => {
                    for _ in 0..(1 + next() % 8) {
                        if !bytes.is_empty() {
                            let at = (next() % bytes.len() as u64) as usize;
                            bytes[at] = next() as u8;
                        }
                    }
                }
                2 => bytes.extend((0..(next() % 64)).map(|_| next() as u8)),
                _ => {}
            }
            let source = peers[(next() % 3) as usize];
            let transport = peers[(next() % 3) as usize];
            let observation = harness.dispatch(CHAIN, &bytes, source, transport);
            check_invariants(&observation);
            if observation.decode_failed {
                failed += 1;
            } else {
                decoded += 1;
            }
        }
        assert!(
            decoded > 100 && failed > 100,
            "decoded={decoded} failed={failed}"
        );
    }

    fn peers_for_bucket(bucket: usize, count: usize) -> Vec<String> {
        let mut peers = Vec::new();
        let mut idx = 0usize;
        while peers.len() < count {
            let candidate = format!("bucket-{bucket}-peer-{idx}");
            if topology_bucket_for_peer(&candidate) == bucket {
                peers.push(candidate);
            }
            idx = idx.saturating_add(1);
        }
        peers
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

    fn sample_tx_with_fee(txid: &str, fee: u64) -> Transaction {
        Transaction {
            txid: txid.into(),
            version: 1,
            inputs: vec![],
            outputs: vec![],
            fee,
            nonce: 1,
        }
    }

    fn sample_block(hash: &str, height: usize) -> Block {
        Block {
            hash: hash.into(),
            header: pulsedag_core::types::BlockHeader {
                version: 1,
                parents: vec![],
                timestamp: 1,
                difficulty: 1,
                nonce: 1,
                merkle_root: "mr".into(),
                state_root: "sr".into(),
                blue_score: 1,
                height: height as u64,
            },
            transactions: vec![],
        }
    }

    fn relay_outbound_tx_for_test(state: &mut InnerState, id: &str, now: u64) -> bool {
        if !should_relay_outbound_tx(state, id, now) {
            return false;
        }
        record_outbound_tx_relay(state, id, now);
        true
    }

    fn valid_compact_relay_block() -> Block {
        let transactions = vec![
            sample_tx("coinbase"),
            sample_tx("compact-tx-a"),
            sample_tx("compact-tx-b"),
        ];
        let header = BlockHeader {
            version: 1,
            parents: vec!["parent-a".into(), "parent-b".into()],
            timestamp: 1,
            difficulty: 1,
            nonce: 1,
            merkle_root: compute_merkle_root(&transactions),
            state_root: "state".into(),
            blue_score: 2,
            height: 2,
        };
        Block {
            hash: compute_block_hash(&header),
            header,
            transactions,
        }
    }

    fn compact_relay_protocol_capabilities(chain_id: &str) -> ProtocolCapabilitiesV1 {
        let state = pulsedag_core::genesis::init_chain_state(chain_id.to_string());
        ProtocolCapabilitiesV1 {
            capabilities_version: crate::messages::P2P_PROTOCOL_CAPABILITIES_VERSION,
            protocol_identity: pulsedag_core::ProtocolActivationIdentity::activated_v2(
                chain_id.to_string(),
                state.dag.genesis_hash,
                pulsedag_core::GHOSTDAG_V1_ORDERING_VERSION.to_string(),
            ),
            consensus_metadata_schema_version: pulsedag_core::CONSENSUS_METADATA_SCHEMA_VERSION,
            finality_policy_version: pulsedag_core::GHOSTDAG_V1_FINALITY_POLICY_VERSION.to_string(),
            supports_dag_frontier: true,
            supports_consensus_metadata: true,
            high_cadence_allowed: false,
        }
    }

    fn compact_relay_test_state(connected: &[&str], authorized: &[&str]) -> InnerState {
        let chain_id = "compact-auto-selection-test";
        let protocol_capabilities = compact_relay_protocol_capabilities(chain_id);
        let compact_capabilities = CompactRelayCapabilitiesV1::canonical(chain_id);
        let mut state = InnerState {
            chain_id: chain_id.to_string(),
            mode: P2P_MODE_LIBP2P_REAL.to_string(),
            connected_peers: connected.iter().map(|peer| (*peer).to_string()).collect(),
            ..InnerState::default()
        };
        state
            .protocol_capability_transport
            .configure_local_capabilities(chain_id, protocol_capabilities.clone())
            .unwrap();
        state
            .compact_relay_runtime
            .configure_local(chain_id, compact_capabilities.clone())
            .unwrap();

        for peer_id in authorized {
            let mut remote = ProtocolCapabilityTransportV1::default();
            remote
                .configure_local_capabilities(chain_id, protocol_capabilities.clone())
                .unwrap();
            let carrier = remote
                .encode_tip_message(&NetworkMessage::Tips {
                    chain_id: chain_id.to_string(),
                    tips: Vec::new(),
                    inventory: None,
                })
                .unwrap();
            state
                .protocol_capability_transport
                .decode_from_peer(peer_id, &carrier)
                .unwrap();
            state
                .compact_relay_runtime
                .note_inbound(
                    peer_id,
                    &CompactRelayWireV1::Capabilities(compact_capabilities.clone()),
                )
                .unwrap();
        }

        state
    }

    #[test]
    fn automatic_compact_block_relay_requires_every_connected_peer() {
        let block = valid_compact_relay_block();
        let partial = compact_relay_test_state(&["peer-a", "peer-b"], &["peer-a"]);
        assert!(plan_automatic_compact_block_relay_v1(&partial, &block).is_none());

        let complete =
            compact_relay_test_state(&["peer-b", "peer-a", "peer-a"], &["peer-a", "peer-b"]);
        let (peer_ids, wire) =
            plan_automatic_compact_block_relay_v1(&complete, &block).expect("compact plan");
        assert_eq!(peer_ids, vec!["peer-a".to_string(), "peer-b".to_string()]);
        assert!(matches!(
            wire,
            CompactRelayWireV1::Announce(ref announcement)
                if announcement.block_hash == block.hash
        ));
    }

    #[test]
    fn automatic_block_enqueue_failure_does_not_poison_dedup_or_queue_depth() {
        let block = valid_compact_relay_block();
        let state = compact_relay_test_state(&["peer-a"], &["peer-a"]);
        let (outbound_tx, outbound_rx) = mpsc::unbounded_channel::<OutboundMessage>();
        drop(outbound_rx);
        let handle = Libp2pHandle {
            inner: Arc::new(Mutex::new(state)),
            outbound_tx,
        };

        assert!(handle.broadcast_block(&block).is_err());
        assert!(handle.broadcast_block(&block).is_err());

        let guard = handle.inner.lock().unwrap();
        assert_eq!(guard.queued_messages, 0);
        assert_eq!(guard.queued_block_messages, 0);
        assert_eq!(guard.block_outbound_duplicates_suppressed, 0);
        assert!(!guard
            .outbound_block_seen_at_unix
            .contains_key(&message_id_for_block(&block)));
    }

    #[test]
    fn automatic_compact_block_relay_is_real_network_only() {
        let block = valid_compact_relay_block();
        let mut state = compact_relay_test_state(&["peer-a"], &["peer-a"]);
        state.mode = P2P_MODE_LIBP2P_DEV_LOOPBACK_SKELETON.to_string();
        assert!(plan_automatic_compact_block_relay_v1(&state, &block).is_none());
    }

    #[test]
    fn automatic_compact_block_batch_falls_back_if_session_changes_before_publish() {
        let block = valid_compact_relay_block();
        let mut state = compact_relay_test_state(&["peer-a", "peer-b"], &["peer-a", "peer-b"]);
        let (peer_ids, wire) =
            plan_automatic_compact_block_relay_v1(&state, &block).expect("compact plan");
        state.compact_relay_runtime.peer_disconnected("peer-b");
        let inner = Arc::new(Mutex::new(state));

        let prepared = prepare_automatic_compact_block_relay_v1(
            &inner,
            "compact-auto-selection-test",
            &peer_ids,
            &wire,
            &block,
        )
        .unwrap();
        assert!(matches!(prepared, PreparedAutomaticBlockRelayV1::Full(_)));
    }

    #[test]
    fn automatic_compact_block_batch_falls_back_if_peer_set_changes_before_publish() {
        let block = valid_compact_relay_block();
        let mut state = compact_relay_test_state(&["peer-a", "peer-b"], &["peer-a", "peer-b"]);
        let (peer_ids, wire) =
            plan_automatic_compact_block_relay_v1(&state, &block).expect("compact plan");
        state.connected_peers.push("peer-c".to_string());
        let inner = Arc::new(Mutex::new(state));

        let prepared = prepare_automatic_compact_block_relay_v1(
            &inner,
            "compact-auto-selection-test",
            &peer_ids,
            &wire,
            &block,
        )
        .unwrap();
        assert!(matches!(prepared, PreparedAutomaticBlockRelayV1::Full(_)));
    }

    #[test]
    fn p2p_handle_exposes_only_explicitly_configured_local_protocol_capabilities() {
        let chain_id = "task27-local-capability-read".to_string();
        let stack = build_p2p_stack(P2pMode::Memory {
            chain_id: chain_id.clone(),
            peers: Vec::new(),
        })
        .unwrap();
        assert_eq!(stack.handle.local_protocol_capabilities_v1().unwrap(), None);
        assert!(stack
            .handle
            .protocol_sync_eligible_peers_v1()
            .unwrap()
            .is_empty());

        let state = pulsedag_core::genesis::init_chain_state(chain_id.clone());
        let capabilities = ProtocolCapabilitiesV1 {
            capabilities_version: crate::messages::P2P_PROTOCOL_CAPABILITIES_VERSION,
            protocol_identity: pulsedag_core::ProtocolActivationIdentity::activated_v2(
                chain_id,
                state.dag.genesis_hash,
                pulsedag_core::GHOSTDAG_V1_ORDERING_VERSION.to_string(),
            ),
            consensus_metadata_schema_version: pulsedag_core::CONSENSUS_METADATA_SCHEMA_VERSION,
            finality_policy_version: pulsedag_core::GHOSTDAG_V1_FINALITY_POLICY_VERSION.to_string(),
            supports_dag_frontier: true,
            supports_consensus_metadata: true,
            high_cadence_allowed: false,
        };
        stack
            .handle
            .configure_protocol_capabilities_v1(capabilities.clone())
            .unwrap();
        assert_eq!(
            stack.handle.local_protocol_capabilities_v1().unwrap(),
            Some(capabilities)
        );
    }

    #[test]
    fn peer_failures_increase_backoff_and_lower_score() {
        let state = Arc::new(Mutex::new(InnerState {
            peer_book: HashMap::from([("peer-a".to_string(), PeerHealth::default())]),
            ..Default::default()
        }));

        register_peer_result_at(&state, "peer-a", false, 1_000);
        let first = state
            .lock()
            .unwrap()
            .peer_book
            .get("peer-a")
            .cloned()
            .unwrap();
        register_peer_result_at(&state, "peer-a", false, 1_001);
        let second = state
            .lock()
            .unwrap()
            .peer_book
            .get("peer-a")
            .cloned()
            .unwrap();

        assert!(second.next_retry_unix >= first.next_retry_unix);
        assert!(second.score < first.score);
        assert!(!second.connected);
    }

    #[test]
    fn peer_backoff_is_bounded_for_repeated_failures() {
        let state = Arc::new(Mutex::new(InnerState {
            peer_book: HashMap::from([("peer-a".to_string(), PeerHealth::default())]),
            ..Default::default()
        }));

        for attempt in 0..20 {
            register_peer_result_at(&state, "peer-a", false, 10_000 + attempt);
        }

        let health = state
            .lock()
            .unwrap()
            .peer_book
            .get("peer-a")
            .cloned()
            .unwrap();
        let delay = health.next_retry_unix.saturating_sub(10_000 + 19);
        assert!(delay <= BACKOFF_MAX_SECS + 2);
    }

    #[test]
    fn peer_success_recovers_score_and_connectivity() {
        let state = Arc::new(Mutex::new(InnerState {
            peer_book: HashMap::from([("peer-a".to_string(), PeerHealth::default())]),
            ..Default::default()
        }));

        register_peer_result(&state, "peer-a", false);
        register_peer_result(&state, "peer-a", true);
        let health = state
            .lock()
            .unwrap()
            .peer_book
            .get("peer-a")
            .cloned()
            .unwrap();

        assert!(health.connected);
        assert_eq!(health.fail_streak, 0);
        assert!(health.score > 80);
    }

    #[test]
    fn sync_candidates_prefer_healthy_peers_without_starving_them() {
        let mut state = InnerState::default();
        state.mode = P2P_MODE_LIBP2P_REAL.into();
        state.peer_book.insert(
            "healthy-peer".to_string(),
            PeerHealth {
                score: 110,
                connected: true,
                fail_streak: 0,
                next_retry_unix: 0,
                ..PeerHealth::default()
            },
        );
        state.peer_book.insert(
            "noisy-peer".to_string(),
            PeerHealth {
                score: 70,
                connected: false,
                fail_streak: 5,
                next_retry_unix: now_unix().saturating_add(120),
                recent_failures_unix: vec![now_unix().saturating_sub(1); 4],
                ..PeerHealth::default()
            },
        );

        let ranked = sync_candidates_snapshot(&state);
        assert_eq!(
            ranked.first().map(|p| p.peer_id.as_str()),
            Some("healthy-peer")
        );
        assert!(ranked
            .iter()
            .find(|p| p.peer_id == "noisy-peer")
            .and_then(|p| p.excluded_until_unix)
            .is_some());
    }

    #[test]
    fn memory_mode_tracks_publish_metrics_by_topic() {
        let (handle, _inbound_rx) = MemoryP2pHandle::new("testnet".into(), vec!["peer-a".into()]);
        let tx = sample_tx("tx-1");
        let block = Block {
            hash: "block-1".into(),
            header: pulsedag_core::types::BlockHeader {
                version: 1,
                parents: vec![],
                timestamp: 1,
                difficulty: 1,
                nonce: 1,
                merkle_root: "mr".into(),
                state_root: "sr".into(),
                blue_score: 1,
                height: 1,
            },
            transactions: vec![tx.clone()],
        };

        handle
            .broadcast_transaction(&tx)
            .expect("memory mode tx broadcast should succeed");
        handle
            .broadcast_block(&block)
            .expect("memory mode block broadcast should succeed");
        let status = handle
            .status()
            .expect("memory mode status should be available");

        assert_eq!(status.mode, P2P_MODE_MEMORY_SIMULATED);
        assert_eq!(status.publish_attempts, 2);
        assert_eq!(status.broadcasted_messages, 2);
        assert_eq!(status.seen_message_ids, 2);
        assert_eq!(status.per_topic_publishes.get("memory-txs"), Some(&1));
        assert_eq!(status.per_topic_publishes.get("memory-blocks"), Some(&1));
        assert_eq!(status.peer_reconnect_attempts, 0);
        assert_eq!(status.peer_recovery_success_count, 0);
    }

    #[test]
    fn chain_id_mismatch_drops_inbound_tx() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let wire = serde_json::to_vec(&NetworkMessage::NewTransaction {
            chain_id: "wrongnet".into(),
            transaction: sample_tx("tx-wrong-chain"),
        })
        .expect("serialize tx announcement");

        dispatch_network_message("testnet", &wire, None, &inner, &inbound_tx);

        assert!(inbound_rx.try_recv().is_err());
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_chain_mismatch_dropped, 1);
        assert_eq!(guard.tx_inbound_received, 0);
    }

    #[test]
    fn oversized_inbound_tx_message_is_rejected() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let mut tx = sample_tx("tx-too-large");
        tx.outputs.push(pulsedag_core::types::TxOutput {
            address: "a".repeat(MAX_TX_MESSAGE_BYTES),
            amount: 1,
        });
        let wire = serde_json::to_vec(&NetworkMessage::NewTransaction {
            chain_id: "testnet".into(),
            transaction: tx,
        })
        .expect("serialize tx announcement");

        dispatch_network_message("testnet", &wire, None, &inner, &inbound_tx);

        assert!(inbound_rx.try_recv().is_err());
        let guard = inner.lock().unwrap();
        // Refused before decoding: a transaction message may not exceed the
        // non-block limit, which equals MAX_TX_MESSAGE_BYTES.
        assert_eq!(MAX_TX_MESSAGE_BYTES, MAX_NON_BLOCK_MESSAGE_BYTES);
        assert_eq!(guard.inbound_oversized_rejected_total, 1);
        assert_eq!(guard.tx_inbound_received, 0);
        assert_eq!(
            guard.last_drop_reason.as_deref(),
            Some("oversized_for_message_kind")
        );
    }

    #[test]
    fn inbound_tx_rate_guard_suppresses_spam() {
        let mut state = InnerState::default();
        let now = 1_000;

        for _ in 0..TX_INBOUND_SOFT_MAX_PER_WINDOW {
            assert!(admit_inbound_tx_rate(&mut state, now));
        }
        assert!(!admit_inbound_tx_rate(&mut state, now));
        assert_eq!(
            state.tx_inbound_rate_window_count,
            TX_INBOUND_SOFT_MAX_PER_WINDOW
        );
    }

    #[test]
    fn duplicate_tx_announcements_are_suppressed() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let tx = sample_tx("tx-dup-announcement");
        let wire = serde_json::to_vec(&NetworkMessage::NewTransaction {
            chain_id: "testnet".into(),
            transaction: tx,
        })
        .expect("serialize tx announcement");

        dispatch_network_message("testnet", &wire, None, &inner, &inbound_tx);
        dispatch_network_message("testnet", &wire, None, &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Transaction(_))
        ));
        assert!(inbound_rx.try_recv().is_err());
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_messages, 1);
        assert_eq!(guard.inbound_duplicates_suppressed, 1);
    }

    #[test]
    fn outbound_tx_first_seen_relay_still_occurs() {
        let (handle, _inbound_rx) = MemoryP2pHandle::new("testnet".into(), vec!["peer-a".into()]);
        let tx = sample_tx("tx-first-seen");

        handle
            .broadcast_transaction(&tx)
            .expect("first-time relay should succeed");

        let status = handle.status().expect("status should be available");
        assert_eq!(status.publish_attempts, 1);
        assert_eq!(status.broadcasted_messages, 1);
        assert_eq!(status.tx_outbound_first_seen_relayed, 1);
        assert_eq!(status.tx_outbound_duplicates_suppressed, 0);
    }

    #[test]
    fn repeated_tx_relay_storm_is_deduped_without_counter_inflation() {
        let (handle, _inbound_rx) = MemoryP2pHandle::new("testnet".into(), vec!["peer-a".into()]);
        let tx = sample_tx("tx-storm");

        for _ in 0..10 {
            handle
                .broadcast_transaction(&tx)
                .expect("duplicate relay should not error");
        }

        let status = handle.status().expect("status should be available");
        assert_eq!(status.publish_attempts, 1);
        assert_eq!(status.broadcasted_messages, 1);
        assert_eq!(status.tx_outbound_first_seen_relayed, 1);
        assert_eq!(status.tx_outbound_duplicates_suppressed, 9);
    }

    #[test]
    fn higher_priority_tx_relay_bypasses_budget_pressure() {
        let mut state = InnerState::default();
        state.queued_messages = TX_BUDGET_LOAD_SHED_QUEUE_DEPTH_THRESHOLD;
        let now = 2_000;

        for idx in 0..TX_RELAY_BUDGET_PER_WINDOW {
            let tx_id = format!("tx-fill-{idx}");
            assert!(should_relay_outbound_tx(&mut state, &tx_id, now));
            assert!(admit_tx_relay_under_budget(&mut state, &tx_id, 1, now));
            record_outbound_tx_relay(&mut state, &tx_id, now);
        }

        let overflow_id = "tx-budget-overflow";
        assert!(should_relay_outbound_tx(&mut state, overflow_id, now));
        assert!(!admit_tx_relay_under_budget(
            &mut state,
            overflow_id,
            1,
            now
        ));

        let priority_id = "tx-priority";
        assert!(should_relay_outbound_tx(&mut state, priority_id, now));
        assert!(admit_tx_relay_under_budget(
            &mut state,
            priority_id,
            TX_PRIORITY_FEE_THRESHOLD,
            now,
        ));
        record_outbound_tx_relay(&mut state, priority_id, now);

        assert_eq!(
            state.tx_outbound_first_seen_relayed,
            TX_RELAY_BUDGET_PER_WINDOW + 1
        );
        assert_eq!(state.tx_outbound_priority_relayed, 1);
        assert_eq!(state.tx_outbound_budget_suppressed, 1);
    }

    #[test]
    fn tx_relay_budget_preserves_normal_traffic_levels() {
        let (handle, _inbound_rx) = MemoryP2pHandle::new("testnet".into(), vec!["peer-a".into()]);
        let normal_traffic_count = TX_RELAY_BUDGET_PER_WINDOW / 4;

        for idx in 0..normal_traffic_count {
            handle
                .broadcast_transaction(&sample_tx_with_fee(&format!("tx-normal-{idx}"), 5))
                .expect("normal relay should not error");
        }

        let status = handle.status().expect("status should be available");
        assert_eq!(status.publish_attempts, normal_traffic_count);
        assert_eq!(status.tx_outbound_budget_suppressed, 0);
        assert_eq!(status.tx_outbound_first_seen_relayed, normal_traffic_count);
    }

    #[test]
    fn budget_suppressed_tx_is_not_marked_as_outbound_duplicate() {
        let mut state = InnerState::default();
        state.tx_budget_window_started_unix = 1_000;
        state.tx_budget_window_relays = TX_RELAY_BUDGET_PER_WINDOW;
        state.queued_messages = TX_BUDGET_LOAD_SHED_QUEUE_DEPTH_THRESHOLD;
        let tx_id = (0..1_000)
            .map(|idx| format!("tx-budget-suppressed-first-attempt-{idx}"))
            .find(|id| !message_id_hash(id).is_multiple_of(TX_RELAY_BUDGET_OVERFLOW_SAMPLE_EVERY))
            .expect("should find a tx id that does not pass overflow sampling");

        assert!(should_relay_outbound_tx(&mut state, &tx_id, 1_000));
        assert!(!admit_tx_relay_under_budget(&mut state, &tx_id, 1, 1_000));
        assert!(should_relay_outbound_tx(&mut state, &tx_id, 1_001));
        assert_eq!(state.tx_outbound_first_seen_relayed, 0);
        assert_eq!(state.tx_outbound_duplicates_suppressed, 0);
    }

    #[test]
    fn repeated_block_relay_storm_is_deduped_without_counter_inflation() {
        let (handle, _inbound_rx) = MemoryP2pHandle::new("testnet".into(), vec!["peer-a".into()]);
        let block = Block {
            hash: "block-storm".into(),
            header: pulsedag_core::types::BlockHeader {
                version: 1,
                parents: vec!["genesis".into()],
                timestamp: 1,
                difficulty: 1,
                nonce: 1,
                merkle_root: "mr".into(),
                state_root: "sr".into(),
                blue_score: 1,
                height: 1,
            },
            transactions: vec![sample_tx("tx-for-block-storm")],
        };

        for _ in 0..10 {
            handle
                .broadcast_block(&block)
                .expect("duplicate block relay should not error");
        }

        let status = handle.status().expect("status should be available");
        assert_eq!(status.publish_attempts, 1);
        assert_eq!(status.broadcasted_messages, 1);
        assert_eq!(status.block_outbound_first_seen_relayed, 1);
        assert_eq!(status.block_outbound_duplicates_suppressed, 9);
        assert_eq!(status.block_outbound_recovery_relayed, 0);
    }

    #[test]
    fn outbound_dedup_is_windowed_and_allows_restart_relay() {
        let mut state = InnerState::default();
        assert!(relay_outbound_tx_for_test(&mut state, "tx-windowed", 1_000));
        assert!(!relay_outbound_tx_for_test(
            &mut state,
            "tx-windowed",
            1_010
        ));
        assert!(relay_outbound_tx_for_test(
            &mut state,
            "tx-windowed",
            1_000 + TX_OUTBOUND_DEDUP_WINDOW_SECS + 1
        ));

        let (handle_a, _inbound_rx_a) =
            MemoryP2pHandle::new("testnet".into(), vec!["peer-a".into()]);
        let tx = sample_tx("tx-after-restart");
        handle_a
            .broadcast_transaction(&tx)
            .expect("first handle relay should succeed");
        let status_a = handle_a.status().expect("status should be available");
        assert_eq!(status_a.publish_attempts, 1);

        let (handle_b, _inbound_rx_b) =
            MemoryP2pHandle::new("testnet".into(), vec!["peer-a".into()]);
        handle_b
            .broadcast_transaction(&tx)
            .expect("post-restart relay should not be suppressed");
        let status_b = handle_b.status().expect("status should be available");
        assert_eq!(status_b.publish_attempts, 1);
    }

    #[test]
    fn recovery_rebroadcast_allows_one_duplicate_per_rejoin_event() {
        let mut state = InnerState::default();
        assert!(relay_outbound_tx_for_test(&mut state, "tx-recovery", 1_000));
        assert!(should_relay_outbound_block(
            &mut state,
            "block-recovery",
            1_000
        ));
        assert!(!relay_outbound_tx_for_test(
            &mut state,
            "tx-recovery",
            1_001
        ));
        assert!(!should_relay_outbound_block(
            &mut state,
            "block-recovery",
            1_001
        ));

        let shared = Arc::new(Mutex::new(state));
        register_peer_result_at(&shared, "peer-a", true, 1_002);

        let mut guard = shared.lock().unwrap();
        assert!(relay_outbound_tx_for_test(&mut guard, "tx-recovery", 1_003));
        assert!(should_relay_outbound_block(
            &mut guard,
            "block-recovery",
            1_003
        ));
        assert!(!relay_outbound_tx_for_test(
            &mut guard,
            "tx-recovery",
            1_004
        ));
        assert!(!should_relay_outbound_block(
            &mut guard,
            "block-recovery",
            1_004
        ));
        assert_eq!(guard.tx_outbound_recovery_relayed, 1);
        assert_eq!(guard.block_outbound_recovery_relayed, 1);
    }

    #[test]
    fn churn_rejoin_recovery_relay_rearms_and_then_reconverges() {
        let shared = Arc::new(Mutex::new(InnerState::default()));
        {
            let mut guard = shared.lock().unwrap();
            assert!(relay_outbound_tx_for_test(&mut guard, "tx-churn", 2_000));
            assert!(!relay_outbound_tx_for_test(&mut guard, "tx-churn", 2_001));
        }

        register_peer_result_at(&shared, "peer-a", false, 2_010);
        register_peer_result_at(&shared, "peer-a", true, 2_020);
        {
            let mut guard = shared.lock().unwrap();
            assert!(relay_outbound_tx_for_test(&mut guard, "tx-churn", 2_021));
            assert!(!relay_outbound_tx_for_test(&mut guard, "tx-churn", 2_022));
        }

        register_peer_result_at(&shared, "peer-a", false, 2_030);
        register_peer_result_at(&shared, "peer-a", true, 2_040);
        let mut guard = shared.lock().unwrap();
        assert!(relay_outbound_tx_for_test(&mut guard, "tx-churn", 2_041));
        assert!(!relay_outbound_tx_for_test(&mut guard, "tx-churn", 2_042));
        assert_eq!(guard.tx_outbound_recovery_relayed, 2);
        assert!(guard.tx_outbound_duplicates_suppressed >= 3);
    }

    #[test]
    fn connected_peers_truth_flag_is_mode_dependent() {
        assert!(!mode_connected_peers_are_real_network(
            P2P_MODE_MEMORY_SIMULATED
        ));
        assert!(!mode_connected_peers_are_real_network(
            P2P_MODE_LIBP2P_DEV_LOOPBACK_SKELETON
        ));
        assert!(mode_connected_peers_are_real_network(P2P_MODE_LIBP2P_REAL));
    }

    #[test]
    fn connected_peer_semantics_label_is_mode_dependent() {
        assert_eq!(
            connected_peers_semantics(P2P_MODE_MEMORY_SIMULATED),
            "simulated-or-internal-peer-observations"
        );
        assert_eq!(
            connected_peers_semantics(P2P_MODE_LIBP2P_DEV_LOOPBACK_SKELETON),
            "simulated-or-internal-peer-observations"
        );
        assert_eq!(
            connected_peers_semantics(P2P_MODE_LIBP2P_REAL),
            "real-network-connected-peers"
        );
    }

    #[test]
    fn block_messages_are_prioritized_over_non_block_messages() {
        let inner = Arc::new(Mutex::new(InnerState {
            queued_messages: 4,
            queued_block_messages: 1,
            queued_non_block_messages: 3,
            ..Default::default()
        }));
        let mut queue = OutboundPriorityQueue::default();
        enqueue_outbound_message(
            &inner,
            &mut queue,
            OutboundMessage::Transaction(sample_tx("tx-a")),
        );
        enqueue_outbound_message(
            &inner,
            &mut queue,
            OutboundMessage::Transaction(sample_tx("tx-b")),
        );
        enqueue_outbound_message(
            &inner,
            &mut queue,
            OutboundMessage::Block(Block {
                hash: "block-priority".into(),
                header: pulsedag_core::types::BlockHeader {
                    version: 1,
                    parents: vec![],
                    timestamp: 1,
                    difficulty: 1,
                    nonce: 1,
                    merkle_root: "mr".into(),
                    state_root: "sr".into(),
                    blue_score: 1,
                    height: 1,
                },
                transactions: vec![],
            }),
        );
        enqueue_outbound_message(
            &inner,
            &mut queue,
            OutboundMessage::Transaction(sample_tx("tx-c")),
        );

        let first = pop_outbound_message(&inner, &mut queue).expect("must pop");
        assert!(matches!(first, OutboundMessage::Block(_)));
    }

    #[test]
    fn mixed_bursty_queue_avoids_non_block_starvation() {
        let inner = Arc::new(Mutex::new(InnerState {
            queued_messages: 18,
            queued_block_messages: 16,
            queued_non_block_messages: 2,
            ..Default::default()
        }));
        let mut queue = OutboundPriorityQueue::default();
        for idx in 0..16 {
            enqueue_outbound_message(
                &inner,
                &mut queue,
                OutboundMessage::Block(Block {
                    hash: format!("block-{idx}"),
                    header: pulsedag_core::types::BlockHeader {
                        version: 1,
                        parents: vec![],
                        timestamp: 1,
                        difficulty: 1,
                        nonce: 1,
                        merkle_root: "mr".into(),
                        state_root: "sr".into(),
                        blue_score: 1,
                        height: idx + 1,
                    },
                    transactions: vec![],
                }),
            );
        }
        enqueue_outbound_message(
            &inner,
            &mut queue,
            OutboundMessage::Transaction(sample_tx("tx-1")),
        );
        enqueue_outbound_message(
            &inner,
            &mut queue,
            OutboundMessage::Transaction(sample_tx("tx-2")),
        );

        let mut tx_seen = 0;
        for _ in 0..10 {
            let msg = pop_outbound_message(&inner, &mut queue).expect("message exists");
            if matches!(msg, OutboundMessage::Transaction(_)) {
                tx_seen += 1;
            }
        }
        assert!(tx_seen >= 1);
        let status = inner.lock().unwrap();
        assert!(status.queue_starvation_relief_picks >= 1);
    }

    #[test]
    fn relay_lanes_keep_priority_txs_moving_without_starving_standard_lane() {
        let inner = Arc::new(Mutex::new(InnerState {
            queued_messages: 12,
            queued_block_messages: 8,
            queued_non_block_messages: 4,
            ..Default::default()
        }));
        let mut queue = OutboundPriorityQueue::default();
        for idx in 0..8 {
            enqueue_outbound_message(
                &inner,
                &mut queue,
                OutboundMessage::Block(Block {
                    hash: format!("lane-block-{idx}"),
                    header: pulsedag_core::types::BlockHeader {
                        version: 1,
                        parents: vec![],
                        timestamp: 1,
                        difficulty: 1,
                        nonce: 1,
                        merkle_root: "mr".into(),
                        state_root: "sr".into(),
                        blue_score: 1,
                        height: idx + 1,
                    },
                    transactions: vec![],
                }),
            );
        }
        for idx in 0..3 {
            enqueue_outbound_message(
                &inner,
                &mut queue,
                OutboundMessage::Transaction(sample_tx_with_fee(
                    &format!("lane-priority-{idx}"),
                    TX_PRIORITY_FEE_THRESHOLD,
                )),
            );
        }
        enqueue_outbound_message(
            &inner,
            &mut queue,
            OutboundMessage::Transaction(sample_tx_with_fee("lane-standard", 1)),
        );

        let mut saw_standard = false;
        let mut priority_picks = 0;
        for _ in 0..12 {
            if let Some(OutboundMessage::Transaction(tx)) = pop_outbound_message(&inner, &mut queue)
            {
                if tx.fee >= TX_PRIORITY_FEE_THRESHOLD {
                    priority_picks += 1;
                } else {
                    saw_standard = true;
                }
            }
        }
        assert!(saw_standard);
        assert!(priority_picks >= 2);
        let status = inner.lock().unwrap();
        assert!(status.queue_priority_tx_lane_picks >= 2);
        assert!(status.queue_standard_tx_lane_picks >= 1);
    }

    #[test]
    fn recovery_rebroadcast_budget_is_bounded_during_rejoin_storms() {
        let mut state = InnerState::default();
        state.recovery_rebroadcast_generation = 1;
        state.recovery_rebroadcast_until_unix = 1_200;
        state.recovery_rebroadcast_budget_window_started_unix = 1_000;
        state.recovery_rebroadcast_budget_used = RECOVERY_REBROADCAST_BUDGET_PER_WINDOW;
        state
            .outbound_tx_seen_at_unix
            .insert("tx-recovery-budget".into(), 1_005);

        assert!(!relay_outbound_tx_for_test(
            &mut state,
            "tx-recovery-budget",
            1_006
        ));
        assert_eq!(state.tx_outbound_recovery_budget_suppressed, 1);
        assert_eq!(state.tx_outbound_recovery_relayed, 0);
    }

    #[test]
    fn anti_spam_budget_only_activates_under_load_and_preserves_healthy_flow() {
        let mut state = InnerState::default();
        state.tx_budget_window_started_unix = 1_000;
        state.tx_budget_window_relays = TX_RELAY_BUDGET_PER_WINDOW;

        assert!(admit_tx_relay_under_budget(
            &mut state,
            "tx-healthy-not-loaded",
            1,
            1_000
        ));
        assert_eq!(state.tx_outbound_budget_suppressed, 0);

        state.queued_messages = TX_BUDGET_LOAD_SHED_QUEUE_DEPTH_THRESHOLD;
        let blocked_id = (0..1_000)
            .map(|idx| format!("tx-loaded-budget-suppressed-{idx}"))
            .find(|id| !message_id_hash(id).is_multiple_of(TX_RELAY_BUDGET_OVERFLOW_SAMPLE_EVERY))
            .expect("need deterministic blocked id");
        assert!(!admit_tx_relay_under_budget(
            &mut state,
            &blocked_id,
            1,
            1_000
        ));
        assert_eq!(state.tx_outbound_budget_suppressed, 1);
    }

    #[test]
    fn outbound_backpressure_is_bounded_and_explicit() {
        let mut state = InnerState {
            queued_messages: OUTBOUND_QUEUE_SOFT_CAP,
            ..Default::default()
        };
        assert!(queue_backpressure_reject(
            &mut state,
            "outbound_queue_backpressure_tx"
        ));
        assert_eq!(state.queue_backpressure_drops, 1);
        assert_eq!(
            state.last_drop_reason.as_deref(),
            Some("outbound_queue_backpressure_tx")
        );
    }

    #[test]
    fn strict_sync_enqueue_reports_backpressure_without_sending() {
        let (outbound_tx, mut outbound_rx) = mpsc::unbounded_channel::<OutboundMessage>();
        let handle = Libp2pHandle {
            inner: Arc::new(Mutex::new(InnerState {
                queued_messages: OUTBOUND_QUEUE_SOFT_CAP,
                ..Default::default()
            })),
            outbound_tx,
        };

        let error = handle
            .queue_sync_message_required(OutboundMessage::GetTips, "strict-test")
            .expect_err("strict enqueue must report backpressure");
        assert!(error
            .to_string()
            .contains("strict-test rejected by outbound queue backpressure"));
        assert!(outbound_rx.try_recv().is_err());

        let guard = handle.inner.lock().unwrap();
        assert_eq!(guard.queue_backpressure_drops, 1);
        assert_eq!(
            guard.last_drop_reason.as_deref(),
            Some("outbound_queue_backpressure_sync")
        );
    }

    #[test]
    fn strict_sync_enqueue_rolls_back_depth_if_outbound_channel_is_closed() {
        let (outbound_tx, outbound_rx) = mpsc::unbounded_channel::<OutboundMessage>();
        drop(outbound_rx);
        let handle = Libp2pHandle {
            inner: Arc::new(Mutex::new(InnerState::default())),
            outbound_tx,
        };

        handle
            .queue_sync_message_required(OutboundMessage::GetTips, "closed-channel-test")
            .expect_err("closed outbound channel must fail");

        let guard = handle.inner.lock().unwrap();
        assert_eq!(guard.queued_messages, 0);
        assert_eq!(guard.queued_block_messages, 0);
        assert_eq!(guard.queued_non_block_messages, 0);
    }

    #[test]
    fn compact_full_block_fallback_enqueues_canonical_block_data() {
        let (outbound_tx, mut outbound_rx) = mpsc::unbounded_channel::<OutboundMessage>();
        let handle = Libp2pHandle {
            inner: Arc::new(Mutex::new(InnerState::default())),
            outbound_tx,
        };
        let block = sample_block("compact-full-fallback", 7);
        handle
            .send_compact_relay_full_block_fallback_v1(&block.hash, Some(&block))
            .expect("compact full-block fallback enqueue");

        assert!(matches!(
            outbound_rx.try_recv(),
            Ok(OutboundMessage::BlockData {
                block: Some(queued),
                request_id: None,
                request_hash: Some(request_hash),
            }) if queued.hash == block.hash && request_hash == block.hash
        ));
    }

    #[test]
    fn burst_heavy_mix_preserves_standard_lane_fairness() {
        let inner = Arc::new(Mutex::new(InnerState {
            queued_messages: 40,
            queued_block_messages: 30,
            queued_non_block_messages: 10,
            ..Default::default()
        }));
        let mut queue = OutboundPriorityQueue::default();
        for idx in 0..30 {
            enqueue_outbound_message(
                &inner,
                &mut queue,
                OutboundMessage::Block(sample_block(&format!("burst-block-{idx}"), idx + 1)),
            );
        }
        for idx in 0..8 {
            enqueue_outbound_message(
                &inner,
                &mut queue,
                OutboundMessage::Transaction(sample_tx_with_fee(
                    &format!("burst-prio-{idx}"),
                    TX_PRIORITY_FEE_THRESHOLD,
                )),
            );
        }
        for idx in 0..2 {
            enqueue_outbound_message(
                &inner,
                &mut queue,
                OutboundMessage::Transaction(sample_tx_with_fee(&format!("burst-std-{idx}"), 1)),
            );
        }

        let mut std_picks = 0;
        for _ in 0..40 {
            if let Some(OutboundMessage::Transaction(tx)) = pop_outbound_message(&inner, &mut queue)
            {
                if tx.fee < TX_PRIORITY_FEE_THRESHOLD {
                    std_picks += 1;
                }
            }
        }
        assert!(std_picks >= 1);
    }

    #[test]
    fn tx_recovery_credit_drains_after_burst_and_reconverges() {
        let inner = Arc::new(Mutex::new(InnerState {
            queued_messages: 12,
            queued_block_messages: 8,
            queued_non_block_messages: 4,
            ..Default::default()
        }));
        let mut queue = OutboundPriorityQueue::default();
        for idx in 0..8 {
            enqueue_outbound_message(
                &inner,
                &mut queue,
                OutboundMessage::Block(sample_block(&format!("recovery-block-{idx}"), idx + 1)),
            );
        }
        for idx in 0..4 {
            enqueue_outbound_message(
                &inner,
                &mut queue,
                OutboundMessage::Transaction(sample_tx_with_fee(&format!("recovery-tx-{idx}"), 1)),
            );
        }
        for _ in 0..12 {
            let _ = pop_outbound_message(&inner, &mut queue);
        }
        assert_eq!(queue.tx_recovery_credit, 0);
    }

    #[test]
    fn queue_counters_remain_coherent_through_drain() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        {
            let mut guard = inner.lock().unwrap();
            guard.queued_messages = 5;
            guard.queued_block_messages = 2;
            guard.queued_non_block_messages = 3;
            guard.queue_max_depth = 5;
        }

        let mut queue = OutboundPriorityQueue::default();
        for idx in 0..2 {
            enqueue_outbound_message(
                &inner,
                &mut queue,
                OutboundMessage::Block(Block {
                    hash: format!("block-c-{idx}"),
                    header: pulsedag_core::types::BlockHeader {
                        version: 1,
                        parents: vec![],
                        timestamp: 1,
                        difficulty: 1,
                        nonce: 1,
                        merkle_root: "mr".into(),
                        state_root: "sr".into(),
                        blue_score: 1,
                        height: idx + 1,
                    },
                    transactions: vec![],
                }),
            );
        }
        for idx in 0..3 {
            enqueue_outbound_message(
                &inner,
                &mut queue,
                OutboundMessage::Transaction(sample_tx(&format!("tx-c-{idx}"))),
            );
        }

        for _ in 0..5 {
            let _ = pop_outbound_message(&inner, &mut queue);
        }
        let status = inner.lock().unwrap();
        assert_eq!(status.queued_messages, 0);
        assert_eq!(status.queued_block_messages, 0);
        assert_eq!(status.queued_non_block_messages, 0);
        assert_eq!(
            status.dequeued_block_messages + status.dequeued_non_block_messages,
            5
        );
    }

    fn peer_state_env_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        LOCK.get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .expect("peer state env lock poisoned")
    }

    fn unique_peer_state_path(prefix: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "pulsedag-peer-state-{prefix}-{}-{nanos}.json",
            std::process::id()
        ))
    }

    #[tokio::test]
    async fn restart_rehydrates_peer_health_without_claiming_real_connectivity() {
        let _env_lock = peer_state_env_lock();
        let path = unique_peer_state_path("rehydrate");
        std::env::set_var("PULSEDAG_P2P_PEER_STATE_PATH", &path);

        let now = now_unix();
        let persisted = HashMap::from([(
            "peer-rejoin".to_string(),
            PeerHealth {
                score: 145,
                fail_streak: 0,
                next_retry_unix: now,
                connected: true,
                last_seen_unix: Some(now),
                last_successful_connect_unix: Some(now),
                last_recovery_unix: Some(now),
                recent_failures_unix: vec![now.saturating_sub(10)],
                ..PeerHealth::default()
            },
        )]);
        persist_peer_book(&path, &persisted);

        let bootstrap_key = identity::Keypair::generate_ed25519();
        let bootstrap_peer = PeerId::from(bootstrap_key.public());
        let bootstrap_addr = format!("/ip4/127.0.0.1/tcp/19080/p2p/{bootstrap_peer}");
        let cfg = Libp2pConfig {
            chain_id: "testnet".into(),
            listen_addr: "/ip4/127.0.0.1/tcp/30333".into(),
            bootstrap: vec![bootstrap_addr],
            enable_mdns: false,
            enable_kademlia: false,
            connection_slot_budget: 8,
            sync_selection_stickiness_secs: 30,
            runtime: Libp2pRuntimeMode::DevLoopbackSkeleton,
            identity_path: None,
        };
        let (handle, _rx) = Libp2pHandle::new(cfg).expect("libp2p handle should init");
        let status = handle.status().expect("status should work");

        assert_eq!(status.mode, P2P_MODE_LIBP2P_DEV_LOOPBACK_SKELETON);
        assert!(status.connected_peers.is_empty());
        assert!(!mode_connected_peers_are_real_network(&status.mode));
        assert_eq!(status.peer_recovery.len(), 2);
        let rejoin = status
            .peer_recovery
            .iter()
            .find(|peer| peer.peer_id == "peer-rejoin")
            .cloned()
            .expect("persisted peer should be surfaced");
        assert_eq!(rejoin.last_seen_unix, Some(now));
        assert_eq!(rejoin.last_successful_connect_unix, Some(now));
        assert_eq!(rejoin.recent_failures_unix.len(), 1);

        std::env::remove_var("PULSEDAG_P2P_PEER_STATE_PATH");
        let _ = fs::remove_file(path);
    }

    #[tokio::test]
    async fn corrupt_peer_metadata_fails_safe_on_startup() {
        let _env_lock = peer_state_env_lock();
        let path = unique_peer_state_path("corrupt");
        std::env::set_var("PULSEDAG_P2P_PEER_STATE_PATH", &path);
        fs::write(&path, b"{ definitely-not-json").expect("write corrupt peer snapshot");

        let bootstrap_key = identity::Keypair::generate_ed25519();
        let bootstrap_peer = PeerId::from(bootstrap_key.public());
        let bootstrap_addr = format!("/ip4/127.0.0.1/tcp/19080/p2p/{bootstrap_peer}");
        let cfg = Libp2pConfig {
            chain_id: "testnet".into(),
            listen_addr: "/ip4/127.0.0.1/tcp/30334".into(),
            bootstrap: vec![bootstrap_addr],
            enable_mdns: false,
            enable_kademlia: false,
            connection_slot_budget: 8,
            sync_selection_stickiness_secs: 30,
            runtime: Libp2pRuntimeMode::DevLoopbackSkeleton,
            identity_path: None,
        };
        let (handle, _rx) = Libp2pHandle::new(cfg).expect("libp2p handle should init");
        let status = handle.status().expect("status should work");
        assert!(status
            .peer_recovery
            .iter()
            .any(|peer| peer.peer_id == bootstrap_peer.to_string()));

        std::env::remove_var("PULSEDAG_P2P_PEER_STATE_PATH");
        let _ = fs::remove_file(path);
    }

    #[test]
    fn stale_peer_records_are_dropped_during_load() {
        let now = now_unix();
        let stale = now
            .saturating_sub(PEER_RECORD_MAX_AGE_SECS)
            .saturating_sub(100);
        let fresh = now.saturating_sub(60);
        let loaded = sanitize_loaded_peer_book(
            HashMap::from([
                (
                    "peer-stale".to_string(),
                    PeerHealth {
                        last_seen_unix: Some(stale),
                        ..PeerHealth::default()
                    },
                ),
                (
                    "peer-fresh".to_string(),
                    PeerHealth {
                        last_seen_unix: Some(fresh),
                        connected: true,
                        ..PeerHealth::default()
                    },
                ),
            ]),
            now,
        );
        assert!(!loaded.contains_key("peer-stale"));
        let fresh_peer = loaded.get("peer-fresh").expect("fresh peer should survive");
        assert!(!fresh_peer.connected);
    }

    #[test]
    fn reconnect_uses_loaded_history_and_respects_cooldown() {
        let now = now_unix();
        let state = Arc::new(Mutex::new(InnerState {
            peer_book: sanitize_loaded_peer_book(
                HashMap::from([(
                    "peer-a".to_string(),
                    PeerHealth {
                        next_retry_unix: now.saturating_add(120),
                        last_seen_unix: Some(now.saturating_sub(10)),
                        ..PeerHealth::default()
                    },
                )]),
                now,
            ),
            ..Default::default()
        }));

        register_peer_result_at(&state, "peer-a", false, now.saturating_add(5));
        let guard = state.lock().unwrap();
        let health = guard.peer_book.get("peer-a").cloned().unwrap();
        assert!(health.next_retry_unix >= now.saturating_add(120));
        assert!(health.cooldown_suppressed_count >= 1);
        assert_eq!(health.last_seen_unix, Some(now.saturating_add(5)));
    }

    #[test]
    fn peer_recovery_reduces_backoff_and_increments_metrics() {
        let state = Arc::new(Mutex::new(InnerState {
            peer_book: HashMap::from([("peer-a".to_string(), PeerHealth::default())]),
            ..Default::default()
        }));

        register_peer_result_at(&state, "peer-a", false, 1_000);
        let failed = state
            .lock()
            .unwrap()
            .peer_book
            .get("peer-a")
            .cloned()
            .unwrap();

        register_peer_result_at(&state, "peer-a", true, 1_020);
        let guard = state.lock().unwrap();
        let recovered = guard.peer_book.get("peer-a").cloned().unwrap();

        assert!(failed.next_retry_unix > 1_000);
        assert_eq!(recovered.next_retry_unix, 1_020);
        assert_eq!(recovered.recovery_success_count, 1);
        assert_eq!(guard.peer_recovery_success_count, 1);
        assert_eq!(guard.last_peer_recovery_unix, Some(1_020));
    }

    #[test]
    fn repeated_failures_flap_and_cooldown_are_suppressed() {
        let state = Arc::new(Mutex::new(InnerState {
            peer_book: HashMap::from([("peer-a".to_string(), PeerHealth::default())]),
            ..Default::default()
        }));

        register_peer_result_at(&state, "peer-a", false, 2_000);
        register_peer_result_at(&state, "peer-a", false, 2_001);
        register_peer_result_at(&state, "peer-a", true, 2_010);
        register_peer_result_at(&state, "peer-a", false, 2_020);
        register_peer_result_at(&state, "peer-a", true, 2_030);
        register_peer_result_at(&state, "peer-a", false, 2_040);

        let guard = state.lock().unwrap();
        let health = guard.peer_book.get("peer-a").cloned().unwrap();
        assert!(guard.peer_cooldown_suppressed_count >= 1);
        assert!(guard.peer_flap_suppressed_count >= 1);
        assert!(health.flap_suppressed_count >= 1);
        assert!(health.suppressed_until_unix >= health.next_retry_unix);
    }

    #[test]
    fn peer_recovery_snapshot_is_sorted_and_stable() {
        let mut state = InnerState::default();
        state.peer_book.insert(
            "peer-b".into(),
            PeerHealth {
                connected: false,
                next_retry_unix: 5_000,
                ..PeerHealth::default()
            },
        );
        state.peer_book.insert(
            "peer-a".into(),
            PeerHealth {
                connected: true,
                recovery_success_count: 2,
                ..PeerHealth::default()
            },
        );

        let (_cooldown, _flap, _, _, _, _, _, _, _, _, _, _, _, snapshot) =
            peer_recovery_snapshot(&state);
        assert_eq!(snapshot.len(), 2);
        assert_eq!(snapshot[0].peer_id, "peer-a");
        assert_eq!(snapshot[1].peer_id, "peer-b");
        assert_eq!(snapshot[0].recovery_success_count, 2);
    }

    #[test]
    fn peers_transition_coherently_across_lifecycle_tiers() {
        let state = Arc::new(Mutex::new(InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            peer_book: HashMap::from([("peer-a".to_string(), PeerHealth::default())]),
            ..Default::default()
        }));
        register_peer_result_at(&state, "peer-a", false, 10_000);
        register_peer_result_at(&state, "peer-a", false, 10_010);
        {
            let guard = state.lock().unwrap();
            let health = guard.peer_book.get("peer-a").unwrap();
            assert_eq!(peer_lifecycle_tier(health, 10_011), "cooldown");
            assert_eq!(peer_recovery_tier(health, 10_011), "assisted");
        }
        register_peer_result_at(&state, "peer-a", true, 10_200);
        let guard = state.lock().unwrap();
        let health = guard.peer_book.get("peer-a").unwrap();
        assert_eq!(peer_lifecycle_tier(health, 10_201), "recovering");
        assert_eq!(peer_recovery_tier(health, 10_201), "recovering");
    }

    #[test]
    fn recovering_peer_remains_visible_in_status() {
        let mut state = InnerState::default();
        state.mode = P2P_MODE_LIBP2P_REAL.into();
        state.connection_slot_budget = 2;
        state.active_connections.insert("peer-recovering".into(), 1);
        state.peer_book.insert(
            "peer-recovering".into(),
            PeerHealth {
                connected: true,
                score: 82,
                fail_streak: 1,
                recent_failures_unix: vec![now_unix().saturating_sub(1)],
                ..PeerHealth::default()
            },
        );

        refresh_connected_peers_from_health(&mut state);
        let status = peer_recovery_snapshot(&state).13;
        let peer = status
            .iter()
            .find(|peer| peer.peer_id == "peer-recovering")
            .expect("recovering peer remains in diagnostics");

        assert!(state
            .connected_peers
            .contains(&"peer-recovering".to_string()));
        assert_eq!(peer.lifecycle_tier, "recovering");
        assert!(peer.health_states.iter().any(|state| state == "recovering"));
        assert!(peer.health_states.iter().any(|state| state == "active"));
    }

    #[test]
    fn cooldown_does_not_zero_peer_count_when_connections_exist() {
        let mut state = InnerState::default();
        state.mode = P2P_MODE_LIBP2P_REAL.into();
        state.connection_slot_budget = 1;
        state.active_connections.insert("peer-cooling".into(), 1);
        state.peer_book.insert(
            "peer-cooling".into(),
            PeerHealth {
                connected: true,
                score: 25,
                fail_streak: 5,
                next_retry_unix: now_unix().saturating_add(120),
                ..PeerHealth::default()
            },
        );

        refresh_connected_peers_from_health(&mut state);

        assert_eq!(state.connected_peers, vec!["peer-cooling".to_string()]);
        assert_eq!(peer_recovery_snapshot(&state).7, 1);
    }

    #[test]
    fn sync_peer_selection_has_fallback_peers() {
        let mut state = InnerState::default();
        state.mode = P2P_MODE_LIBP2P_REAL.into();
        state.connection_slot_budget = 2;
        let now = now_unix();
        for (peer, retry_offset) in [("peer-a", 60), ("peer-b", 120)] {
            state.active_connections.insert(peer.into(), 1);
            state.peer_book.insert(
                peer.into(),
                PeerHealth {
                    connected: true,
                    score: 70,
                    fail_streak: 2,
                    next_retry_unix: now.saturating_add(retry_offset),
                    ..PeerHealth::default()
                },
            );
        }

        refresh_connected_peers_from_health(&mut state);
        let ranked = sync_candidates_snapshot(&state);
        let selected = update_selected_sync_peer(&mut state, &ranked, now);

        assert_eq!(state.connected_peers.len(), 2);
        assert!(selected.is_some());
        assert_eq!(peer_recovery_snapshot(&state).10, 2);
    }

    #[test]
    fn degraded_peers_are_cooled_down_without_starving_healthy_peers() {
        let mut state = InnerState::default();
        state.mode = P2P_MODE_LIBP2P_REAL.into();
        state.connection_slot_budget = 3;
        state.peer_book.insert(
            "peer-healthy".into(),
            PeerHealth {
                connected: true,
                score: 120,
                ..PeerHealth::default()
            },
        );
        state.peer_book.insert(
            "peer-degraded-a".into(),
            PeerHealth {
                connected: true,
                score: 40,
                fail_streak: 4,
                ..PeerHealth::default()
            },
        );
        state.peer_book.insert(
            "peer-degraded-b".into(),
            PeerHealth {
                connected: true,
                score: 30,
                fail_streak: 5,
                ..PeerHealth::default()
            },
        );
        state.active_connections.insert("peer-healthy".into(), 1);
        state.active_connections.insert("peer-degraded-a".into(), 1);

        refresh_connected_peers_from_health(&mut state);
        assert_eq!(
            state.connected_peers.first().map(String::as_str),
            Some("peer-healthy")
        );
        assert_eq!(state.connected_peers.len(), 2);
    }

    #[test]
    fn connection_shaping_reduces_churn_loops_under_stress() {
        let mut state = InnerState::default();
        state.mode = P2P_MODE_LIBP2P_REAL.into();
        state.connection_slot_budget = 2;
        state.sync_selection_stickiness_secs = 30;
        for (peer, score) in [("peer-a", 110), ("peer-b", 108), ("peer-c", 80)] {
            state.peer_book.insert(
                peer.into(),
                PeerHealth {
                    connected: true,
                    score,
                    ..PeerHealth::default()
                },
            );
        }
        state.active_connections.insert("peer-a".into(), 1);
        state.active_connections.insert("peer-b".into(), 1);
        state.active_connections.insert("peer-c".into(), 1);

        refresh_connected_peers_from_health(&mut state);
        let ranked = sync_candidates_snapshot(&state);
        let first = update_selected_sync_peer(&mut state, &ranked, 20_000).unwrap();
        state.connected_peers = vec!["peer-a".into(), "peer-b".into()];
        let second = update_selected_sync_peer(&mut state, &ranked, 20_010).unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn adaptive_budgeting_is_deterministic_within_bounded_conditions() {
        let mut state = InnerState::default();
        state.mode = P2P_MODE_LIBP2P_REAL.into();
        state.connection_slot_budget = 6;
        for peer in ["peer-h1", "peer-h2", "peer-h3"] {
            state.peer_book.insert(
                peer.into(),
                PeerHealth {
                    connected: true,
                    score: 100,
                    ..PeerHealth::default()
                },
            );
        }
        for peer in ["peer-d1", "peer-d2", "peer-d3"] {
            state.peer_book.insert(
                peer.into(),
                PeerHealth {
                    connected: true,
                    score: 20,
                    fail_streak: 4,
                    ..PeerHealth::default()
                },
            );
        }
        let first = adaptive_connection_slot_budget(&state, 42_000);
        let second = adaptive_connection_slot_budget(&state, 42_000);
        assert_eq!(first, second);
        assert!((state.connection_slot_budget / 2..=state.connection_slot_budget).contains(&first));
    }

    #[test]
    fn adaptive_pressure_controls_reduce_reconnect_churn_when_degraded() {
        let mut state = InnerState::default();
        state.mode = P2P_MODE_LIBP2P_REAL.into();
        state.connection_slot_budget = 8;
        for idx in 0..8 {
            state.peer_book.insert(
                format!("peer-{idx}"),
                PeerHealth {
                    connected: true,
                    score: 30,
                    fail_streak: 5,
                    ..PeerHealth::default()
                },
            );
        }
        let reduced = adaptive_connection_slot_budget(&state, 99_000);
        assert!(reduced < state.connection_slot_budget);
        refresh_connected_peers_from_health(&mut state);
        assert!(state.connected_peers.len() <= reduced);
    }

    #[test]
    fn sync_candidate_selection_deprioritizes_slow_or_degraded_peers() {
        let mut state = InnerState::default();
        state.mode = P2P_MODE_LIBP2P_REAL.into();
        state.peer_book.insert(
            "peer-fast".into(),
            PeerHealth {
                connected: true,
                score: 130,
                recovery_success_count: 2,
                next_retry_unix: 0,
                ..PeerHealth::default()
            },
        );
        state.peer_book.insert(
            "peer-slow".into(),
            PeerHealth {
                connected: true,
                score: 140,
                fail_streak: 3,
                next_retry_unix: now_unix().saturating_add(120),
                recent_failures_unix: vec![now_unix()],
                ..PeerHealth::default()
            },
        );
        state.active_connections.insert("peer-fast".into(), 1);
        state.active_connections.insert("peer-slow".into(), 1);

        refresh_connected_peers_from_health(&mut state);
        assert_eq!(
            state.connected_peers.first().map(String::as_str),
            Some("peer-fast")
        );
    }

    #[test]
    fn refresh_connected_peers_excludes_disconnected_ranked_candidates() {
        let mut state = InnerState::default();
        state.mode = P2P_MODE_LIBP2P_REAL.into();
        state.peer_book.insert(
            "peer-live".into(),
            PeerHealth {
                connected: true,
                score: 95,
                ..PeerHealth::default()
            },
        );
        state.peer_book.insert(
            "peer-offline".into(),
            PeerHealth {
                connected: false,
                score: 150,
                next_retry_unix: 0,
                suppressed_until_unix: 0,
                ..PeerHealth::default()
            },
        );

        state.active_connections.insert("peer-live".into(), 1);

        refresh_connected_peers_from_health(&mut state);

        assert_eq!(state.connected_peers, vec!["peer-live".to_string()]);
    }

    #[test]
    fn connection_budget_caps_connected_peer_surface() {
        let mut state = InnerState::default();
        state.mode = P2P_MODE_LIBP2P_REAL.into();
        state.connection_slot_budget = 2;
        for (id, score) in [("peer-a", 120), ("peer-b", 115), ("peer-c", 110)] {
            state.peer_book.insert(
                id.into(),
                PeerHealth {
                    connected: true,
                    score,
                    ..PeerHealth::default()
                },
            );
        }

        state.active_connections.insert("peer-a".into(), 1);
        state.active_connections.insert("peer-b".into(), 1);

        refresh_connected_peers_from_health(&mut state);
        assert_eq!(state.connected_peers.len(), 2);
        assert_eq!(
            state.connected_peers,
            vec!["peer-a".to_string(), "peer-b".to_string()]
        );
    }

    #[test]
    fn topology_diversity_prevents_slot_collapse_when_alternatives_exist() {
        let mut state = InnerState::default();
        state.mode = P2P_MODE_LIBP2P_REAL.into();
        state.connection_slot_budget = 4;
        let peers_bucket_0 = peers_for_bucket(0, 6);
        let peers_bucket_1 = peers_for_bucket(1, 3);
        for peer in peers_bucket_0.iter().chain(peers_bucket_1.iter()) {
            state.peer_book.insert(
                peer.clone(),
                PeerHealth {
                    connected: true,
                    score: 120,
                    ..PeerHealth::default()
                },
            );
        }

        for peer in peers_bucket_0
            .iter()
            .take(2)
            .chain(peers_bucket_1.iter().take(2))
        {
            state.active_connections.insert(peer.clone(), 1);
        }

        refresh_connected_peers_from_health(&mut state);

        let bucket_0_selected = state
            .connected_peers
            .iter()
            .filter(|peer| topology_bucket_for_peer(peer) == 0)
            .count();
        let bucket_1_selected = state
            .connected_peers
            .iter()
            .filter(|peer| topology_bucket_for_peer(peer) == 1)
            .count();
        assert_eq!(state.connected_peers.len(), 4);
        assert!(bucket_0_selected <= 2);
        assert!(bucket_1_selected >= 1);
    }

    #[test]
    fn topology_diversity_metrics_are_bounded_and_deterministic() {
        let peers = vec![
            "peer-alpha".to_string(),
            "peer-beta".to_string(),
            "peer-gamma".to_string(),
            "peer-delta".to_string(),
        ];

        let first = topology_stats_for_connected_peers(&peers);
        let second = topology_stats_for_connected_peers(&peers);

        assert_eq!(first, second);
        assert_eq!(first.0, TOPOLOGY_BUCKET_COUNT);
        assert!(first.1 <= TOPOLOGY_BUCKET_COUNT);
        assert!(first.2 <= 10_000);
        assert!(first.3 <= 10_000);
    }

    #[test]
    fn topology_aware_shaping_still_respects_health_and_budget_constraints() {
        let mut state = InnerState::default();
        state.mode = P2P_MODE_LIBP2P_REAL.into();
        state.connection_slot_budget = 2;
        state.peer_book.insert(
            "healthy-a".into(),
            PeerHealth {
                connected: true,
                score: 130,
                ..PeerHealth::default()
            },
        );
        state.peer_book.insert(
            "healthy-b".into(),
            PeerHealth {
                connected: true,
                score: 120,
                ..PeerHealth::default()
            },
        );
        state.peer_book.insert(
            "suppressed-high-score".into(),
            PeerHealth {
                connected: true,
                score: 200,
                suppressed_until_unix: u64::MAX,
                ..PeerHealth::default()
            },
        );

        state.active_connections.insert("healthy-a".into(), 1);
        state.active_connections.insert("healthy-b".into(), 1);

        refresh_connected_peers_from_health(&mut state);
        let ranked = sync_candidates_snapshot(&state);
        let selected = update_selected_sync_peer(&mut state, &ranked, 42).unwrap();

        assert_eq!(state.connected_peers.len(), 2);
        assert!(!state
            .connected_peers
            .iter()
            .any(|p| p == "suppressed-high-score"));
        assert!(state.connected_peers.iter().any(|p| p == &selected));
    }

    #[test]
    fn sticky_sync_peer_selection_avoids_churn_loops() {
        let mut state = InnerState::default();
        state.mode = P2P_MODE_LIBP2P_REAL.into();
        state.sync_selection_stickiness_secs = 30;
        state.connection_slot_budget = 1;
        state.selected_sync_peer = Some("peer-a".into());
        state.sync_selection_sticky_until_unix = 10_020;
        state.connected_peers = vec!["peer-a".into()];

        let first = update_selected_sync_peer(&mut state, &[], 10_000);
        assert_eq!(first.as_deref(), Some("peer-a"));

        state.connected_peers = vec!["peer-b".into()];
        let second = update_selected_sync_peer(&mut state, &[], 10_005);
        assert_eq!(second.as_deref(), Some("peer-b"));
        assert!(state.sync_selection_sticky_until_unix >= 10_035);
    }

    #[test]
    fn constrained_slots_keep_selection_coherent_with_connected_set() {
        let mut state = InnerState::default();
        state.mode = P2P_MODE_LIBP2P_REAL.into();
        state.connection_slot_budget = 1;
        state.sync_selection_stickiness_secs = 0;
        state.peer_book.insert(
            "peer-primary".into(),
            PeerHealth {
                connected: true,
                score: 140,
                ..PeerHealth::default()
            },
        );
        state.peer_book.insert(
            "peer-secondary".into(),
            PeerHealth {
                connected: true,
                score: 130,
                ..PeerHealth::default()
            },
        );
        state.active_connections.insert("peer-primary".into(), 1);

        refresh_connected_peers_from_health(&mut state);
        let ranked = sync_candidates_snapshot(&state);
        let selected = update_selected_sync_peer(&mut state, &ranked, 1_000).unwrap();
        assert_eq!(state.connected_peers, vec!["peer-primary".to_string()]);
        assert_eq!(selected, "peer-primary".to_string());
    }

    #[test]
    fn selected_sync_peer_does_not_flap_on_small_rank_advantage_during_churn() {
        let mut state = InnerState::default();
        state.mode = P2P_MODE_LIBP2P_REAL.into();
        state.sync_selection_stickiness_secs = 0;
        state.selected_sync_peer = Some("peer-a".into());
        state.connected_peers = vec!["peer-a".into(), "peer-b".into()];
        let ranked = vec![
            RankedSyncPeer {
                peer_id: "peer-b".into(),
                rank_score: 115,
                excluded_until_unix: None,
            },
            RankedSyncPeer {
                peer_id: "peer-a".into(),
                rank_score: 108,
                excluded_until_unix: None,
            },
        ];

        let selected = update_selected_sync_peer(&mut state, &ranked, 100).unwrap();
        assert_eq!(selected, "peer-a");
    }

    #[test]
    fn rejoin_convergence_switches_deterministically_after_sticky_window() {
        let mut state = InnerState::default();
        state.mode = P2P_MODE_LIBP2P_REAL.into();
        state.sync_selection_stickiness_secs = 20;
        state.selected_sync_peer = Some("peer-a".into());
        state.connected_peers = vec!["peer-a".into(), "peer-b".into()];

        let ranked = vec![
            RankedSyncPeer {
                peer_id: "peer-b".into(),
                rank_score: 180,
                excluded_until_unix: None,
            },
            RankedSyncPeer {
                peer_id: "peer-a".into(),
                rank_score: 110,
                excluded_until_unix: None,
            },
        ];
        let during_churn = update_selected_sync_peer(&mut state, &ranked, 1_000).unwrap();
        assert_eq!(during_churn, "peer-b");
        let sticky_until = state.sync_selection_sticky_until_unix;

        state.connected_peers = vec!["peer-a".into(), "peer-b".into()];
        let rejoined_ranked = vec![
            RankedSyncPeer {
                peer_id: "peer-a".into(),
                rank_score: 190,
                excluded_until_unix: None,
            },
            RankedSyncPeer {
                peer_id: "peer-b".into(),
                rank_score: 120,
                excluded_until_unix: None,
            },
        ];
        let still_sticky =
            update_selected_sync_peer(&mut state, &rejoined_ranked, sticky_until - 1).unwrap();
        assert_eq!(still_sticky, "peer-b");

        let converged =
            update_selected_sync_peer(&mut state, &rejoined_ranked, sticky_until + 1).unwrap();
        assert_eq!(converged, "peer-a");
    }

    #[test]
    fn selected_sync_peer_prefers_highest_ranked_candidate_over_connected_order() {
        let mut state = InnerState::default();
        state.mode = P2P_MODE_LIBP2P_REAL.into();
        state.connected_peers = vec!["peer-z".into(), "peer-a".into()];
        let ranked = vec![
            RankedSyncPeer {
                peer_id: "peer-a".into(),
                rank_score: 200,
                excluded_until_unix: None,
            },
            RankedSyncPeer {
                peer_id: "peer-z".into(),
                rank_score: 90,
                excluded_until_unix: None,
            },
        ];

        let selected = update_selected_sync_peer(&mut state, &ranked, 42).unwrap();
        assert_eq!(selected, "peer-a");
    }

    #[test]
    fn selected_sync_peer_tie_break_is_lexicographically_stable() {
        let mut state = InnerState::default();
        state.mode = P2P_MODE_LIBP2P_REAL.into();
        state.connected_peers = vec!["peer-a".into(), "peer-b".into()];
        let ranked = vec![
            RankedSyncPeer {
                peer_id: "peer-b".into(),
                rank_score: 120,
                excluded_until_unix: None,
            },
            RankedSyncPeer {
                peer_id: "peer-a".into(),
                rank_score: 120,
                excluded_until_unix: None,
            },
        ];
        let selected_first = update_selected_sync_peer(&mut state, &ranked, 100).unwrap();
        let selected_second = update_selected_sync_peer(&mut state, &ranked, 101).unwrap();
        assert_eq!(selected_first, "peer-a");
        assert_eq!(selected_second, "peer-a");
    }

    #[test]
    fn selected_sync_peer_equal_health_prefers_freshest_higher_direct_tip() {
        let now = 1_000;
        let mut state = InnerState {
            chain_id: "test-chain".to_string(),
            mode: P2P_MODE_LIBP2P_REAL.into(),
            selected_sync_peer: Some("peer-low".into()),
            connected_peers: vec!["peer-low".into(), "peer-high".into()],
            ..InnerState::default()
        };
        state.active_connections.insert("peer-low".into(), 1);
        state.active_connections.insert("peer-high".into(), 1);
        assert!(note_remote_tip_inventory(
            &mut state,
            "peer-low",
            TipInventoryStatus {
                chain_id: "test-chain".into(),
                selected_tip: Some("tip-low".into()),
                selected_height: Some(15),
                selected_blue_score: Some(15),
                ordered_dag_tip: Some("tip-low".into()),
                state_root_digest: Some("root-low".into()),
                observed_at_unix: now,
                inventory_generation: 1,
            },
            now,
            "Tips",
        ));
        assert!(note_remote_tip_inventory(
            &mut state,
            "peer-high",
            TipInventoryStatus {
                chain_id: "test-chain".into(),
                selected_tip: Some("tip-high".into()),
                selected_height: Some(24),
                selected_blue_score: Some(24),
                ordered_dag_tip: Some("tip-high".into()),
                state_root_digest: Some("root-high".into()),
                observed_at_unix: now,
                inventory_generation: 1,
            },
            now,
            "Tips",
        ));
        let ranked = vec![
            RankedSyncPeer {
                peer_id: "peer-low".into(),
                rank_score: 255,
                excluded_until_unix: None,
            },
            RankedSyncPeer {
                peer_id: "peer-high".into(),
                rank_score: 255,
                excluded_until_unix: None,
            },
        ];

        let selected = update_selected_sync_peer(&mut state, &ranked, now).unwrap();
        assert_eq!(selected, "peer-high");
    }

    #[test]
    fn selected_sync_peer_health_rank_still_beats_tip_height() {
        let now = 2_000;
        let mut state = InnerState {
            chain_id: "test-chain".to_string(),
            mode: P2P_MODE_LIBP2P_REAL.into(),
            connected_peers: vec!["peer-healthy".into(), "peer-tall".into()],
            ..InnerState::default()
        };
        state.active_connections.insert("peer-healthy".into(), 1);
        state.active_connections.insert("peer-tall".into(), 1);
        for (peer, height) in [("peer-healthy", 15_u64), ("peer-tall", 100_u64)] {
            assert!(note_remote_tip_inventory(
                &mut state,
                peer,
                TipInventoryStatus {
                    chain_id: "test-chain".into(),
                    selected_tip: Some(format!("tip-{peer}")),
                    selected_height: Some(height),
                    selected_blue_score: Some(height),
                    ordered_dag_tip: Some(format!("tip-{peer}")),
                    state_root_digest: Some(format!("root-{peer}")),
                    observed_at_unix: now,
                    inventory_generation: 1,
                },
                now,
                "Tips",
            ));
        }
        let ranked = vec![
            RankedSyncPeer {
                peer_id: "peer-healthy".into(),
                rank_score: 200,
                excluded_until_unix: None,
            },
            RankedSyncPeer {
                peer_id: "peer-tall".into(),
                rank_score: 180,
                excluded_until_unix: None,
            },
        ];

        let selected = update_selected_sync_peer(&mut state, &ranked, now).unwrap();
        assert_eq!(selected, "peer-healthy");
    }

    #[test]
    fn sync_candidates_reject_full_multiaddr_peer_ids() {
        let mut state = InnerState::default();
        state.peer_book.insert(
            "/ip4/127.0.0.1/tcp/19080/p2p/12D3KooWBad".into(),
            PeerHealth::default(),
        );
        let ranked = sync_candidates_snapshot(&state);
        assert!(ranked.is_empty());
    }

    #[test]
    fn selection_respects_health_and_budget_constraints_under_hysteresis() {
        let mut state = InnerState::default();
        state.mode = P2P_MODE_LIBP2P_REAL.into();
        state.connection_slot_budget = 1;
        state.sync_selection_stickiness_secs = 0;
        state.peer_book.insert(
            "peer-healthy".into(),
            PeerHealth {
                connected: true,
                score: 90,
                ..PeerHealth::default()
            },
        );
        state.peer_book.insert(
            "peer-suppressed".into(),
            PeerHealth {
                connected: true,
                score: 200,
                suppressed_until_unix: u64::MAX,
                ..PeerHealth::default()
            },
        );
        state.active_connections.insert("peer-healthy".into(), 1);

        refresh_connected_peers_from_health(&mut state);
        let ranked = sync_candidates_snapshot(&state);

        let selected = update_selected_sync_peer(&mut state, &ranked, 10_000).unwrap();
        assert_eq!(state.connected_peers, vec!["peer-healthy".to_string()]);
        assert_eq!(selected, "peer-healthy");
    }

    #[tokio::test]
    async fn real_runtime_mode_initializes_without_loopback_labeling() {
        let bootstrap_key = identity::Keypair::generate_ed25519();
        let bootstrap_peer = PeerId::from(bootstrap_key.public());
        let bootstrap_addr = format!("/ip4/127.0.0.1/tcp/19080/p2p/{bootstrap_peer}");
        let cfg = Libp2pConfig {
            chain_id: "testnet".into(),
            listen_addr: "/ip4/127.0.0.1/tcp/0".into(),
            bootstrap: vec![bootstrap_addr],
            enable_mdns: false,
            enable_kademlia: false,
            connection_slot_budget: 8,
            sync_selection_stickiness_secs: 30,
            runtime: Libp2pRuntimeMode::RealSwarm,
            identity_path: None,
        };

        let (handle, _rx) = Libp2pHandle::new(cfg).expect("real swarm handle should init");
        tokio::time::sleep(Duration::from_millis(50)).await;
        let status = handle.status().expect("status should be available");

        assert_eq!(status.mode, P2P_MODE_LIBP2P_REAL);
        assert!(mode_connected_peers_are_real_network(&status.mode));
        assert_eq!(status.runtime_mode_detail, "swarm-poll-loop-real");
        assert!(status.connected_peers.is_empty());
        let guard = handle.inner.lock().unwrap();
        assert_eq!(
            guard
                .peer_book
                .get(&bootstrap_peer.to_string())
                .map(|h| h.connected),
            Some(false)
        );
    }

    #[tokio::test]
    async fn real_runtime_clears_persisted_connected_flags_on_startup() {
        let path = unique_peer_state_path("real-runtime");
        let (handle, _rx) = {
            let _env_lock = peer_state_env_lock();
            std::env::set_var("PULSEDAG_P2P_PEER_STATE_PATH", &path);

            let persisted = HashMap::from([(
                "persisted-peer".to_string(),
                PeerHealth {
                    connected: true,
                    ..PeerHealth::default()
                },
            )]);
            persist_peer_book(&path, &persisted);

            let cfg = Libp2pConfig {
                chain_id: "testnet".into(),
                listen_addr: "/ip4/127.0.0.1/tcp/0".into(),
                bootstrap: vec![],
                enable_mdns: false,
                enable_kademlia: false,
                connection_slot_budget: 8,
                sync_selection_stickiness_secs: 30,
                runtime: Libp2pRuntimeMode::RealSwarm,
                identity_path: None,
            };

            let handle = Libp2pHandle::new(cfg).expect("real swarm handle should init");
            std::env::remove_var("PULSEDAG_P2P_PEER_STATE_PATH");
            handle
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        let status = handle.status().expect("status should be available");

        assert!(status.connected_peers.is_empty());
        let guard = handle.inner.lock().unwrap();
        assert_ne!(
            guard.peer_book.get("persisted-peer").map(|h| h.connected),
            Some(true)
        );

        let _ = fs::remove_file(path);
    }

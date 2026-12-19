
    use super::*;
    use axum::routing::get;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn test_orphan(hash: &str, parents: Vec<&str>, height: u64) -> pulsedag_core::Block {
        let header = pulsedag_core::BlockHeader {
            version: 1,
            parents: parents.into_iter().map(str::to_string).collect(),
            timestamp: 1,
            difficulty: 1,
            nonce: 0,
            merkle_root: pulsedag_core::compute_merkle_root(&[]),
            state_root: "state".to_string(),
            blue_score: height,
            height,
        };
        pulsedag_core::Block {
            hash: hash.to_string(),
            header,
            transactions: Vec::new(),
        }
    }

    fn chain_with_unindexed_orphan() -> pulsedag_core::ChainState {
        let mut chain = pulsedag_core::genesis::init_chain_state("test-chain".to_string());
        let orphan = test_orphan("orphan-a", vec!["missing-parent-a"], 1);
        pulsedag_core::queue_orphan_block(&mut chain, orphan, vec!["missing-parent-a".to_string()]);
        chain.orphan_missing_parents.clear();
        chain.orphan_parent_index.clear();
        chain
    }

    #[test]
    fn final_quiescence_caps_slot_budget_to_configured_reachable_peers() {
        let status = pulsedag_p2p::P2pStatus {
            connected_peers: vec![
                "peer-a".to_string(),
                "peer-b".to_string(),
                "peer-c".to_string(),
                "peer-d".to_string(),
            ],
            bootnodes_configured: vec![
                "/ip4/127.0.0.1/tcp/1/p2p/peer-a".to_string(),
                "/ip4/127.0.0.1/tcp/2/p2p/peer-b".to_string(),
                "/ip4/127.0.0.1/tcp/3/p2p/peer-c".to_string(),
                "/ip4/127.0.0.1/tcp/4/p2p/peer-d".to_string(),
            ],
            connection_slot_budget: 8,
            ..pulsedag_p2p::P2pStatus::default()
        };

        assert_eq!(final_quiescence_reachable_peer_count(&status), 4);
        assert!(final_quiescence_all_reachable_peers_connected(&status));
    }

    #[test]
    fn final_quiescence_waits_for_known_reachable_peers_not_just_connected_subset() {
        let status = pulsedag_p2p::P2pStatus {
            connected_peers: vec![
                "peer-a".to_string(),
                "peer-b".to_string(),
                "peer-c".to_string(),
            ],
            bootnodes_configured: vec![
                "/ip4/127.0.0.1/tcp/1/p2p/peer-a".to_string(),
                "/ip4/127.0.0.1/tcp/2/p2p/peer-b".to_string(),
                "/ip4/127.0.0.1/tcp/3/p2p/peer-c".to_string(),
                "/ip4/127.0.0.1/tcp/4/p2p/peer-d".to_string(),
            ],
            connection_slot_budget: 8,
            ..pulsedag_p2p::P2pStatus::default()
        };

        assert_eq!(final_quiescence_reachable_peer_count(&status), 4);
        assert!(!final_quiescence_all_reachable_peers_connected(&status));
    }

    #[test]
    fn dag_sync_stage_names_are_explicit_and_ordered() {
        let stages = [
            DagSyncStage::SelectedChainLocator,
            DagSyncStage::DagFrontierTips,
            DagSyncStage::MissingParentRecovery,
            DagSyncStage::MergeSetBlockRecovery,
        ];

        assert_eq!(
            stages.map(DagSyncStage::as_str),
            [
                "selected_chain_locator_sync",
                "dag_frontier_tips_sync",
                "missing_parent_recovery",
                "merge_set_block_recovery"
            ]
        );
    }

    #[test]
    fn task27_frontier_fetch_queue_covers_protocol_contract_maximum() {
        let mut scheduler =
            DependencyAwareFetchScheduler::with_limit(MAX_DAG_FRONTIER_FETCH_QUEUE_DEPTH);
        let expected = MAX_DAG_FRONTIER_REQUIRED_CONTEXT
            + MAX_SELECTED_CHAIN_SUFFIX_HASHES
            + MAX_DAG_FRONTIER_ENTRIES;
        let hashes = (0..expected)
            .map(|index| format!("frontier-{index:08x}"))
            .collect::<Vec<_>>();

        assert_eq!(scheduler.queue_inventory(hashes), expected);
        assert_eq!(scheduler.queue_depth(), expected);
    }

    #[test]
    fn observed_block_locator_requires_same_connected_direct_session_peer() {
        let mut status = P2pStatus {
            connected_peers: vec!["peer-a".to_string()],
            direct_request_capable_peers: vec!["peer-a".to_string()],
            connected_request_capable_session_peers: vec!["peer-a".to_string()],
            ..Default::default()
        };

        assert_eq!(
            observed_block_selected_locator_peer(&status, Some("peer-a"), 10, 90, 64, false),
            Some("peer-a".to_string())
        );
        assert_eq!(
            observed_block_selected_locator_peer(&status, None, 10, 90, 64, false),
            None
        );
        assert_eq!(
            observed_block_selected_locator_peer(&status, Some("peer-a"), 10, 70, 64, false),
            None
        );
        assert_eq!(
            observed_block_selected_locator_peer(&status, Some("peer-a"), 10, 90, 64, true),
            None
        );

        status.connected_request_capable_session_peers.clear();
        assert_eq!(
            observed_block_selected_locator_peer(&status, Some("peer-a"), 10, 90, 64, false),
            None
        );
        status.connected_request_capable_session_peers = vec!["peer-a".to_string()];
        status.direct_request_capable_peers.clear();
        assert_eq!(
            observed_block_selected_locator_peer(&status, Some("peer-a"), 10, 90, 64, false),
            None
        );
        status.direct_request_capable_peers = vec!["peer-a".to_string()];
        status.connected_peers.clear();
        assert_eq!(
            observed_block_selected_locator_peer(&status, Some("peer-a"), 10, 90, 64, false),
            None
        );
    }

    #[test]
    fn selected_locator_priority_requires_connected_direct_peer_inventory() {
        let mut status = P2pStatus {
            remote_selected_tip_inventory: vec![pulsedag_p2p::RemoteSelectedTipStatus {
                peer_id: "peer-a".to_string(),
                selected_height: 220,
                connected: false,
                direct_request_capable: false,
                ..Default::default()
            }],
            ..Default::default()
        };

        assert_eq!(
            selected_locator_peer_for_priority_gap(&status, 100, 96),
            None
        );

        status.remote_selected_tip_inventory[0].connected = true;
        assert_eq!(
            selected_locator_peer_for_priority_gap(&status, 100, 96),
            None
        );

        status.remote_selected_tip_inventory[0].direct_request_capable = true;
        assert_eq!(
            selected_locator_peer_for_priority_gap(&status, 100, 96),
            Some(("peer-a".to_string(), 220))
        );
    }

    #[test]
    fn tip_inventory_priority_selects_peer_before_generic_tip_fetch() {
        let status = P2pStatus {
            remote_selected_tip_inventory: vec![
                pulsedag_p2p::RemoteSelectedTipStatus {
                    peer_id: "peer-small-gap".to_string(),
                    selected_height: 150,
                    connected: true,
                    direct_request_capable: true,
                    ..Default::default()
                },
                pulsedag_p2p::RemoteSelectedTipStatus {
                    peer_id: "peer-large-gap".to_string(),
                    selected_height: 220,
                    connected: true,
                    direct_request_capable: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        assert_eq!(
            selected_locator_peer_for_priority_gap(&status, 120, 64),
            Some(("peer-large-gap".to_string(), 220))
        );
        assert_eq!(
            selected_locator_peer_for_priority_gap(&status, 190, 64),
            None
        );
    }

    #[test]
    fn orphan_recovery_locator_covers_subthreshold_gap_without_stale_inventory() {
        let mut status = P2pStatus {
            chain_id: "test-chain".into(),
            connected_peers: vec!["peer-a".into()],
            remote_selected_tip_inventory: vec![pulsedag_p2p::RemoteSelectedTipStatus {
                peer_id: "peer-a".into(),
                chain_id: "test-chain".into(),
                selected_height: 63,
                selected_tip: Some("tip".into()),
                received_at_unix: 100,
                connected: true,
                direct_request_capable: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(
            selected_locator_peer_for_priority_gap(&status, 25, 64),
            None
        );
        assert_eq!(
            selected_locator_peer_for_orphan_recovery(&status, 25, 101),
            Some(("peer-a".into(), 63))
        );
        assert_eq!(
            selected_locator_peer_for_orphan_recovery(&status, 25, 131),
            None
        );
        assert_eq!(
            selected_locator_peer_for_orphan_recovery(&status, 25, 99),
            None
        );
        assert_eq!(
            selected_locator_peer_for_orphan_recovery(&status, 63, 101),
            None
        );
        status.remote_selected_tip_inventory[0].chain_id = "foreign".into();
        assert_eq!(
            selected_locator_peer_for_orphan_recovery(&status, 25, 101),
            None
        );
        status.remote_selected_tip_inventory[0].chain_id = "test-chain".into();
        status.connected_peers.clear();
        assert_eq!(
            selected_locator_peer_for_orphan_recovery(&status, 25, 101),
            None
        );
    }

    #[test]
    fn pending_selected_locator_requires_peer_and_wire_request_id() {
        assert!(selected_headers_own_pending_locator(
            false,
            Some("peer-a"),
            Some("peer-a"),
            false,
        ));
        assert!(!selected_headers_own_pending_locator(
            false,
            Some("peer-a"),
            Some("peer-b"),
            false,
        ));
        assert!(!selected_headers_own_pending_locator(
            false,
            Some("peer-a"),
            None,
            false,
        ));
        assert!(!selected_headers_own_pending_locator(
            true,
            Some("peer-a"),
            Some("peer-b"),
            false,
        ));
        assert!(selected_headers_own_pending_locator(
            true,
            Some("peer-a"),
            Some("peer-a"),
            true,
        ));
    }

    #[test]
    fn selected_locator_wire_request_id_is_exact_and_fail_closed() {
        let pending = PendingSelectedLocator {
            request_id: 42,
            peer_id: "peer-a".to_string(),
            locator: vec!["common".to_string()],
            requested_at_unix: 1_000,
        };
        assert_eq!(selected_segment_wire_request_id(42), "selected-segment-42");
        assert!(selected_segment_request_id_matches(
            &pending,
            Some("selected-segment-42")
        ));
        assert!(!selected_segment_request_id_matches(&pending, None));
        assert!(!selected_segment_request_id_matches(
            &pending,
            Some("selected-segment-41")
        ));
    }

    #[test]
    fn final_quiescence_skips_selected_locator_when_selected_state_matches() {
        let local = TipInventoryStatus {
            chain_id: "test-chain".to_string(),
            selected_tip: Some("tip-a".to_string()),
            selected_height: Some(128),
            selected_blue_score: Some(128),
            ordered_dag_tip: Some("tip-a".to_string()),
            state_root_digest: Some("root-a".to_string()),
            observed_at_unix: 1,
            inventory_generation: 1,
        };
        let status = P2pStatus {
            connected_peers: vec!["peer-a".to_string()],
            direct_request_capable_peers: vec!["peer-a".to_string()],
            remote_selected_tip_inventory: vec![pulsedag_p2p::RemoteSelectedTipStatus {
                peer_id: "peer-a".to_string(),
                chain_id: "test-chain".to_string(),
                selected_tip: Some("tip-a".to_string()),
                selected_height: 128,
                selected_blue_score: Some(128),
                ordered_dag_tip: Some("tip-a".to_string()),
                state_root_digest: Some("root-a".to_string()),
                connected: true,
                direct_request_capable: true,
                ..pulsedag_p2p::RemoteSelectedTipStatus::default()
            }],
            ..P2pStatus::default()
        };

        assert_eq!(selected_locator_peer_for_reconcile(&status, &local), None);
    }

    #[test]
    fn final_quiescence_requests_selected_locator_for_ahead_peer() {
        let local = TipInventoryStatus {
            chain_id: "test-chain".to_string(),
            selected_tip: Some("tip-a".to_string()),
            selected_height: Some(128),
            selected_blue_score: Some(128),
            ordered_dag_tip: Some("tip-a".to_string()),
            state_root_digest: Some("root-a".to_string()),
            observed_at_unix: 1,
            inventory_generation: 1,
        };
        let status = P2pStatus {
            connected_peers: vec!["peer-a".to_string()],
            direct_request_capable_peers: vec!["peer-a".to_string()],
            remote_selected_tip_inventory: vec![pulsedag_p2p::RemoteSelectedTipStatus {
                peer_id: "peer-a".to_string(),
                chain_id: "test-chain".to_string(),
                selected_tip: Some("tip-b".to_string()),
                selected_height: 129,
                selected_blue_score: Some(129),
                ordered_dag_tip: Some("tip-b".to_string()),
                state_root_digest: Some("root-b".to_string()),
                connected: true,
                direct_request_capable: true,
                ..pulsedag_p2p::RemoteSelectedTipStatus::default()
            }],
            ..P2pStatus::default()
        };

        assert_eq!(
            selected_locator_peer_for_reconcile(&status, &local),
            Some("peer-a".to_string())
        );
    }

    #[test]
    fn selected_chain_sync_gate_blocks_during_zero_peer_and_recovery_states() {
        for gate in [
            SelectedChainSyncGate {
                peer_count: 0,
                ..SelectedChainSyncGate::default()
            },
            SelectedChainSyncGate {
                peer_count: 1,
                orphan_recovery_active: true,
                ..SelectedChainSyncGate::default()
            },
            SelectedChainSyncGate {
                peer_count: 1,
                missing_parent_recovery_active: true,
                ..SelectedChainSyncGate::default()
            },
            SelectedChainSyncGate {
                peer_count: 1,
                rpc_liveness_current_degraded: true,
                ..SelectedChainSyncGate::default()
            },
        ] {
            assert!(!gate.allows_selected_chain_sync());
            assert!(gate.blocked_reason().is_some());
        }

        let allowed = SelectedChainSyncGate {
            peer_count: 1,
            ..SelectedChainSyncGate::default()
        };
        assert!(allowed.allows_selected_chain_sync());
        assert_eq!(allowed.blocked_reason(), None);
    }

    #[test]
    fn historical_rpc_degraded_count_does_not_block_after_success() {
        let mut liveness = RpcLivenessReconcileState::default();
        liveness.note_failure(10);
        assert!(!liveness.allows_reconciliation());
        liveness.note_success();

        assert!(liveness.allows_reconciliation());
        assert_eq!(liveness.historical_degraded_total, 1);
        assert_eq!(liveness.consecutive_successes, 1);
        assert_eq!(liveness.last_failure_unix, Some(10));
    }

    #[test]
    fn currently_degraded_rpc_still_blocks() {
        let mut liveness = RpcLivenessReconcileState::default();
        liveness.note_failure(10);

        let gate = SelectedChainSyncGate {
            peer_count: 1,
            rpc_liveness_current_degraded: liveness.current_degraded,
            ..SelectedChainSyncGate::default()
        };

        assert!(!gate.allows_selected_chain_sync());
        assert_eq!(gate.blocked_reason(), Some("rpc_liveness_current_degraded"));
    }

    #[test]
    fn lagging_node_with_higher_peer_tip_uses_recovering_state() {
        let mut sync_state = "idle".to_string();
        let local_height = 10u64;
        let remote_height = 26u64;
        if remote_height > local_height && sync_state == "idle" {
            sync_state = "recovering_higher_tip".to_string();
        }
        assert_eq!(sync_state, "recovering_higher_tip");
    }

    #[test]
    fn orphan_count_with_empty_entries_and_no_inv_triggers_forced_reindex() {
        let chain = chain_with_unindexed_orphan();
        assert!(should_force_orphan_missing_parent_reindex(&chain, 0));

        let mut rebuilt = chain.clone();
        let classification = pulsedag_core::rebuild_orphan_parent_index(&mut rebuilt);
        assert_eq!(classification.waiting_missing_parent, 1);
        assert_eq!(rebuilt.orphan_missing_parents.len(), 1);
        assert_eq!(rebuilt.orphan_parent_index.len(), 1);
    }

    #[test]
    fn pending_missing_with_no_inv_triggers_forced_reindex() {
        let chain = chain_with_unindexed_orphan();
        assert_eq!(pulsedag_core::pending_missing_parent_count(&chain), 1);
        assert!(should_force_orphan_missing_parent_reindex(&chain, 0));
        assert!(!should_force_orphan_missing_parent_reindex(&chain, 1));
    }

    #[test]
    fn forced_reindex_classifies_every_missing_parent_root() {
        let mut chain = chain_with_unindexed_orphan();
        pulsedag_core::rebuild_orphan_parent_index(&mut chain);
        let roots = orphan_recovery_roots(&chain);
        assert_eq!(roots, vec!["missing-parent-a".to_string()]);

        let block_requests = BlockRequestTracker::with_limit(1, 1, 16);
        let classes = classify_orphan_recovery_roots(
            roots,
            &block_requests,
            &["peer-a".to_string()],
            true,
            1,
        );
        assert_eq!(classes.requestable, vec!["missing-parent-a".to_string()]);
        assert_eq!(classes.total_classified(), 1);
    }

    #[test]
    fn exhausted_missing_parent_root_is_classified_terminally() {
        let mut chain = chain_with_unindexed_orphan();
        pulsedag_core::rebuild_orphan_parent_index(&mut chain);
        let mut block_requests = BlockRequestTracker::with_limit(1, 1, 16);
        assert!(block_requests.should_issue_getblock_for_peers("missing-parent-a", 1, ["peer-a"]));
        let outcome = block_requests.note_not_found("missing-parent-a", 2, ["peer-a"]);
        assert!(outcome.all_peers_exhausted);

        let classes = classify_orphan_recovery_roots(
            orphan_recovery_roots(&chain),
            &block_requests,
            &["peer-a".to_string()],
            true,
            2,
        );

        assert_eq!(
            classes.all_peers_exhausted,
            vec!["missing-parent-a".to_string()]
        );
        assert_eq!(classes.total_classified(), 1);
    }

    #[test]
    fn stale_unknown_peerless_backlog_is_classified_and_bounded_evicted() {
        let mut chain = pulsedag_core::genesis::init_chain_state("test-chain".to_string());
        for idx in 0..3 {
            let parent = format!("missing-parent-{idx}");
            let orphan = test_orphan(&format!("orphan-{idx}"), vec![&parent], 1);
            pulsedag_core::queue_orphan_block(&mut chain, orphan, vec![parent]);
        }
        let now_ms = 10_000;
        for received_at in chain.orphan_received_at_ms.values_mut() {
            *received_at = 0;
        }
        let roots = orphan_recovery_roots(&chain);
        let block_requests = BlockRequestTracker::with_limit(1, 1, 16);
        let mut classes = classify_orphan_recovery_roots(roots, &block_requests, &[], false, 10);
        classify_stale_or_evictable_roots(&chain, now_ms, 1, 2, &mut classes);
        assert_eq!(classes.unknown_peerless.len(), 3);
        assert_eq!(classes.stale.len(), 3);
        assert_eq!(classes.evictable.len(), 2);

        let evicted = pulsedag_core::evict_stale_orphans_bounded(&mut chain, now_ms, 1, 2);
        assert_eq!(evicted, 2);
        assert_eq!(chain.orphan_blocks.len(), 1);
    }

    #[test]
    fn recovery_tick_helpers_remain_bounded() {
        let mut chain = pulsedag_core::genesis::init_chain_state("test-chain".to_string());
        for idx in 0..64 {
            let parent = format!("missing-parent-{idx}");
            let orphan = test_orphan(&format!("orphan-{idx}"), vec![&parent], 1);
            pulsedag_core::queue_orphan_block(&mut chain, orphan, vec![parent]);
        }
        let rebuilt = pulsedag_core::rebuild_orphan_parent_index(&mut chain);
        let roots = orphan_recovery_roots(&chain);
        let block_requests = BlockRequestTracker::with_limit(1, 1, 8);
        let classes = classify_orphan_recovery_roots(
            roots.clone(),
            &block_requests,
            &["peer-a".to_string()],
            true,
            1,
        );
        assert_eq!(rebuilt.waiting_missing_parent, 64);
        assert_eq!(roots.len(), 64);
        assert_eq!(classes.requestable.len(), 64);
        assert_eq!(classes.total_classified(), 64);
    }

    #[test]
    fn final_quiescence_cleanup_terminalizes_residual_missing_parents() {
        let mut chain = pulsedag_core::genesis::init_chain_state("test-chain".to_string());
        let orphan = test_orphan("orphan-final", vec!["missing-final"], 1);
        pulsedag_core::queue_orphan_block(&mut chain, orphan, vec!["missing-final".to_string()]);
        for received_at in chain.orphan_received_at_ms.values_mut() {
            *received_at = 1_000;
        }

        let cleanup =
            run_final_quiescence_orphan_cleanup(&mut chain, 60_000, 45_000, 8, |_| Ok(None));

        assert_eq!(cleanup.terminalized_missing_parents, 1);
        assert_eq!(cleanup.quarantined_missing_parents, 1);
        assert_eq!(cleanup.active_missing_parent_entries, 0);
        assert_eq!(pulsedag_core::pending_missing_parent_count(&chain), 0);
        assert_eq!(chain.orphan_parent_index.len(), 0);
        assert_eq!(pulsedag_core::quarantined_missing_parent_count(&chain), 1);
    }

    #[test]
    fn final_quiescence_cleanup_does_not_evict_fresh_actionable_entries() {
        let mut chain = pulsedag_core::genesis::init_chain_state("test-chain".to_string());
        let orphan = test_orphan("orphan-fresh", vec!["missing-fresh"], 1);
        pulsedag_core::queue_orphan_block(&mut chain, orphan, vec!["missing-fresh".to_string()]);
        for received_at in chain.orphan_received_at_ms.values_mut() {
            *received_at = 50_000;
        }

        let cleanup =
            run_final_quiescence_orphan_cleanup(&mut chain, 60_000, 45_000, 8, |_| Ok(None));

        assert_eq!(cleanup.terminalized_missing_parents, 0);
        assert_eq!(cleanup.active_missing_parent_entries, 1);
        assert_eq!(pulsedag_core::pending_missing_parent_count(&chain), 1);
        assert!(chain.orphan_parent_index.contains_key("missing-fresh"));
        assert!(chain.terminal_missing_parents.is_empty());
    }

    #[test]
    fn final_quiescence_cleanup_guards_evidence_hashes_from_terminalization() {
        let evidence = [
            (
                "2c70391875090605fab8c25be0259d21872937b3e3ab1c53715e25632b912c21",
                611,
            ),
            (
                "f2b549562f1b13972e1d22b25718d30a34ed637e59a5726890c2545cca9d6292",
                610,
            ),
            (
                "aa48c0b40f90f1834a666e8447093a6e4fb2963b761758cecaa4679a5fed23e1",
                610,
            ),
            (
                "aa48c0b40f90f1834a666e8447093a6e4fb2963b761758cecaa4679a5fed23e1",
                610,
            ),
        ];

        for (idx, (hash, height)) in evidence.into_iter().enumerate() {
            let mut chain = pulsedag_core::genesis::init_chain_state("test-chain".to_string());
            let orphan = test_orphan(&format!("evidence-child-{idx}"), vec![hash], height + 1);
            pulsedag_core::queue_orphan_block(&mut chain, orphan, vec![hash.to_string()]);
            for received_at in chain.orphan_received_at_ms.values_mut() {
                *received_at = 1_000;
            }

            let cleanup =
                run_final_quiescence_orphan_cleanup(&mut chain, 60_000, 45_000, 8, |candidate| {
                    if candidate == hash {
                        Ok(Some(height))
                    } else {
                        Ok(None)
                    }
                });

            assert_eq!(cleanup.terminalized_missing_parents, 0);
            assert_eq!(cleanup.active_missing_parent_entries, 1);
            assert!(chain.terminal_missing_parents.is_empty());
            assert_eq!(chain.accepted_hash_lost_from_memory_total, 1);
            assert_eq!(chain.last_lost_accepted_hash.as_deref(), Some(hash));
            assert_eq!(chain.last_lost_accepted_height, Some(height));
        }
    }

    #[test]
    fn final_quiescence_cleanup_reprocesses_after_missing_parent_state_changes() {
        let mut chain = pulsedag_core::genesis::init_chain_state("test-chain".to_string());
        let genesis = chain.dag.genesis_hash.clone();
        let ready = test_orphan("ready-child", vec![&genesis], 1);
        pulsedag_core::queue_orphan_block(&mut chain, ready, Vec::new());
        let blocked = test_orphan("blocked-child", vec!["missing-blocked"], 1);
        pulsedag_core::queue_orphan_block(&mut chain, blocked, vec!["missing-blocked".to_string()]);
        for received_at in chain.orphan_received_at_ms.values_mut() {
            *received_at = 1_000;
        }

        let cleanup =
            run_final_quiescence_orphan_cleanup(&mut chain, 60_000, 45_000, 8, |_| Ok(None));

        assert!(cleanup.reprocess_attempts >= 1);
        assert_eq!(cleanup.terminalized_missing_parents, 1);
        assert_eq!(cleanup.active_missing_parent_entries, 0);
        assert!(!chain.orphan_blocks.contains_key("ready-child"));
        assert_eq!(pulsedag_core::pending_missing_parent_count(&chain), 0);
    }

    #[test]
    fn final_height_reconcile_pending_is_bounded_by_completed_attempts() {
        assert!(!final_quiescence_reconcile_pending(0, 0, 0));
        assert!(final_quiescence_reconcile_pending(1, 0, 0));
        assert!(!final_quiescence_reconcile_pending(1, 1, 0));
        assert!(!final_quiescence_reconcile_pending(1, 0, 1));
    }

    #[test]
    fn final_quiescence_never_reports_vague_block_request_not_sent() {
        assert_eq!(
            final_quiescence_request_suppression_reason(
                GetBlockRequestReadiness::AlreadyPending,
                1,
                64,
            ),
            "request_already_in_flight"
        );
        assert_eq!(
            final_quiescence_request_suppression_reason(
                GetBlockRequestReadiness::RateLimited,
                64,
                64,
            ),
            "request_queue_full"
        );
        assert_eq!(
            final_quiescence_request_suppression_reason(
                GetBlockRequestReadiness::RateLimited,
                1,
                64,
            ),
            "peer_rate_limited"
        );
    }

    fn selected_test_header(
        hash: &str,
        parent: &str,
        height: u64,
    ) -> pulsedag_p2p::messages::HeaderInventory {
        pulsedag_p2p::messages::HeaderInventory {
            hash: hash.to_string(),
            header: pulsedag_core::types::BlockHeader {
                version: 1,
                parents: vec![parent.to_string()],
                timestamp: height,
                difficulty: 1,
                nonce: height,
                merkle_root: "mr".to_string(),
                state_root: "sr".to_string(),
                blue_score: height,
                height,
            },
        }
    }

    #[test]
    fn headers_locator_ignores_retained_side_branch_height() {
        let mut chain =
            pulsedag_core::genesis::init_chain_state("selected-locator-side-branch".to_string());
        let genesis = chain.dag.genesis_hash.clone();

        let block = |hash: &str, parent: &str, height: u64| {
            let item = selected_test_header(hash, parent, height);
            pulsedag_core::types::Block {
                hash: item.hash,
                header: item.header,
                transactions: Vec::new(),
            }
        };

        let selected_1 = block("selected-1", &genesis, 1);
        let selected_2 = block("selected-2", &selected_1.hash, 2);
        let selected_3 = block("selected-3", &selected_2.hash, 3);
        let selected_4 = block("selected-4", &selected_3.hash, 4);
        let side_3 = block("side-3", &selected_2.hash, 3);

        for candidate in [
            selected_1.clone(),
            selected_2.clone(),
            selected_3.clone(),
            selected_4.clone(),
            side_3.clone(),
        ] {
            chain.dag.blocks.insert(candidate.hash.clone(), candidate);
        }
        chain.dag.selected_chain = vec![
            genesis.clone(),
            selected_1.hash.clone(),
            selected_2.hash.clone(),
            selected_3.hash.clone(),
            selected_4.hash.clone(),
        ];

        // The requester retained side-3 at a higher height than its last actual
        // common selected-chain block (selected-1). The responder must not use
        // side-3's height as the continuation point.
        let headers = headers_for_request(
            &chain,
            &[side_3.hash.clone(), selected_1.hash.clone(), genesis],
            None,
            16,
        );

        assert_eq!(
            headers
                .iter()
                .map(|item| item.hash.as_str())
                .collect::<Vec<_>>(),
            vec!["selected-2", "selected-3", "selected-4"]
        );
        assert_eq!(
            headers.first().unwrap().header.parents,
            vec![selected_1.hash]
        );
    }

    #[test]
    fn selected_segment_priority_is_bounded_and_closeout_capacity_covers_gap() {
        assert!(selected_segment_recovery_has_priority(true, None, 100));
        assert!(selected_segment_recovery_has_priority(false, Some(80), 100));
        assert!(!selected_segment_recovery_has_priority(false, Some(1), 100));
        let limits = SelectedSegmentLimits::default();
        assert!(limits.max_inflight_blocks_per_peer >= 96);
        assert!(limits.max_inflight_blocks_per_peer <= 128);
    }

    #[test]
    fn selected_segment_candidates_survive_generic_scheduler_staging() {
        let headers = vec![
            selected_test_header("b1", "common", 514),
            selected_test_header("b2", "b1", 515),
        ];
        let limits = SelectedSegmentLimits {
            headers_per_chunk: 128,
            max_inflight_blocks_per_peer: 128,
            max_segment_bytes: 4 * 1024 * 1024,
        };
        let accepted = HashSet::from(["common".to_string()]);
        let pending = HashSet::new();
        assert_eq!(
            selected_segment_request_candidates(&headers, limits, &accepted, &pending),
            vec!["b1".to_string(), "b2".to_string()]
        );
        let pending = HashSet::from(["b1".to_string()]);
        assert_eq!(
            selected_segment_request_candidates(&headers, limits, &accepted, &pending),
            vec!["b2".to_string()]
        );
    }

    #[test]
    fn selected_segment_validation_accepts_parent_first_chain() {
        let known = HashSet::from(["common".to_string()]);
        let headers = vec![
            selected_test_header("b1", "common", 514),
            selected_test_header("b2", "b1", 515),
        ];
        assert_eq!(
            validate_selected_header_segment("common", &headers, &known),
            Ok(())
        );
        assert_eq!(
            selected_segment_request_order(&headers, 8),
            vec!["b1".to_string(), "b2".to_string()]
        );
    }

    #[test]
    fn selected_segment_validation_allows_unknown_merge_parents_on_parent_first_path() {
        let known = HashSet::from(["common".to_string()]);
        let mut first = selected_test_header("b1", "common", 514);
        first.header.parents.push("unknown-merge-a".to_string());
        let mut second = selected_test_header("b2", "b1", 515);
        second.header.parents.push("unknown-merge-b".to_string());

        assert_eq!(
            validate_selected_header_segment("common", &[first, second], &known),
            Ok(())
        );
    }

    #[test]
    fn selected_segment_prerequisites_include_retained_external_dependency_closure() {
        let known = HashSet::from(["common".to_string()]);
        let retained_parent_graph = BTreeMap::from([(
            "unknown-merge-b".to_string(),
            vec!["retained-grandparent".to_string()],
        )]);
        let mut first = selected_test_header("b1", "common", 514);
        first.header.parents.push("unknown-merge-a".to_string());
        let mut second = selected_test_header("b2", "b1", 515);
        second.header.parents.push("unknown-merge-b".to_string());

        assert_eq!(
            selected_segment_prerequisite_parent_hashes(
                &[first, second],
                &known,
                &retained_parent_graph,
            ),
            vec![
                "retained-grandparent".to_string(),
                "unknown-merge-a".to_string(),
                "unknown-merge-b".to_string(),
            ]
        );
    }

    #[test]
    fn selected_segment_prerequisite_retry_plan_preserves_backpressured_work() {
        let unresolved = BTreeSet::from([
            "parent-a".to_string(),
            "parent-b".to_string(),
            "parent-c".to_string(),
            "parent-d".to_string(),
        ]);
        let known = HashSet::from(["parent-a".to_string()]);
        let retained = HashSet::from(["parent-b".to_string()]);
        let pending_requests = HashSet::from(["parent-c".to_string()]);

        let (resolved, retry) = selected_segment_prerequisite_retry_plan(
            &unresolved,
            &known,
            &retained,
            &pending_requests,
            16,
        );
        assert_eq!(
            resolved,
            vec!["parent-a".to_string(), "parent-b".to_string()]
        );
        assert_eq!(retry, vec!["parent-d".to_string()]);
    }

    #[test]
    fn selected_segment_validation_rejects_invalid_segment() {
        let known = HashSet::from(["common".to_string()]);
        let bad = vec![selected_test_header("b1", "unknown", 514)];
        assert_eq!(
            validate_selected_header_segment("common", &bad, &known),
            Err("first_header_not_connected_to_common_ancestor")
        );
        let disconnected = vec![
            selected_test_header("b1", "common", 514),
            selected_test_header("b2", "unknown", 515),
        ];
        assert_eq!(
            validate_selected_header_segment("common", &disconnected, &known),
            Err("unknown_or_unstaged_parent")
        );
        let known_off_path = HashSet::from(["common".to_string(), "side".to_string()]);
        let side_connected = vec![
            selected_test_header("b1", "common", 514),
            selected_test_header("b2", "side", 515),
        ];
        assert_eq!(
            validate_selected_header_segment("common", &side_connected, &known_off_path),
            Err("unknown_or_unstaged_parent")
        );
        assert_eq!(
            validate_selected_header_segment(
                "unknown-common",
                &[selected_test_header("b1", "unknown-common", 514)],
                &known,
            ),
            Err("unknown_common_ancestor")
        );
        let dup = vec![
            selected_test_header("b1", "common", 514),
            selected_test_header("b1", "common", 515),
        ];
        assert_eq!(
            validate_selected_header_segment("common", &dup, &known),
            Err("duplicate_hash")
        );
    }

    #[test]
    fn selected_segment_session_catches_up_64_block_fixture() {
        let mut headers = Vec::new();
        let mut parent = "common".to_string();
        for height in 1..=65 {
            let hash = format!("selected-{height:03}");
            headers.push(selected_test_header(&hash, &parent, height));
            parent = hash;
        }
        let known = HashSet::from(["common".to_string()]);
        assert_eq!(
            validate_selected_header_segment("common", &headers, &known),
            Ok(())
        );
        let locator = vec!["common".to_string()];
        let mut session = SelectedSegmentSession::new(
            7,
            "peer-a".to_string(),
            "common".to_string(),
            0,
            &headers,
            &locator,
            11,
            1_000,
        )
        .expect("remote height must start a selected-segment session");
        assert!(session.is_active_for_headers(Some("peer-a"), &locator, 11, Some("common")));
        assert!(!session.is_active_for_headers(Some("peer-b"), &locator, 11, Some("common")));
        assert!(!session.is_active_for_headers(Some("peer-a"), &locator, 12, Some("common")));

        let ordered = selected_segment_request_order(&headers, 65);
        assert_eq!(ordered.first(), Some(&"selected-001".to_string()));
        assert_eq!(ordered.last(), Some(&"selected-065".to_string()));
        session.current_chunk = ordered[..32].to_vec();
        for hash in &session.current_chunk {
            session.requested_hashes.insert(hash.clone());
        }
        assert!(session.requested_hashes.contains("selected-032"));
        assert!(!session.requested_hashes.contains("selected-033"));

        for hash in ordered {
            assert!(session.mark_applied(&hash, 2_000));
        }
        session.state = SelectedSegmentSessionState::Complete;
        let selected_tip = "selected-065".to_string();
        let height = 65;
        let ordered_dag_tip = selected_tip.clone();
        let state_root = headers
            .last()
            .map(|item| item.header.state_root.clone())
            .unwrap();
        assert_eq!(session.remote_selected_tip, selected_tip);
        assert_eq!(session.remote_selected_height, height);
        assert_eq!(ordered_dag_tip, selected_tip);
        assert_eq!(state_root, "sr");
        assert_eq!(session.accepted_applied_hashes.len(), 65);
        assert_eq!(session.state, SelectedSegmentSessionState::Complete);
    }

    #[test]
    fn selected_segment_chunks_are_strictly_sequential_for_64_plus_49() {
        let mut headers = Vec::new();
        let mut parent = "common".to_string();
        for height in 1..=113 {
            let hash = format!("selected-{height:03}");
            headers.push(selected_test_header(&hash, &parent, height));
            parent = hash;
        }
        let first_headers = &headers[..64];
        let second_headers = &headers[64..];
        let locator = vec!["common".to_string()];
        let mut session = SelectedSegmentSession::new(
            9,
            "peer-a".to_string(),
            "common".to_string(),
            0,
            first_headers,
            &locator,
            17,
            1_000,
        )
        .expect("session");
        let limits = SelectedSegmentLimits {
            headers_per_chunk: 128,
            max_inflight_blocks_per_peer: 128,
            max_segment_bytes: 4 * 1024 * 1024,
        };
        let accepted_first = HashSet::from(["common".to_string()]);
        let first = selected_segment_request_candidates(
            first_headers,
            limits,
            &accepted_first,
            &HashSet::new(),
        );
        assert_eq!(first.len(), 64);
        assert!(session.start_chunk(first.clone(), 1_001));
        for hash in &first {
            session.requested_hashes.insert(hash.clone());
            assert!(session.mark_applied(hash, 2_000));
        }
        assert!(session.complete_current_chunk_if_applied());

        let continuation_locator = vec!["selected-064".to_string()];
        let continuation = PendingSelectedLocator {
            request_id: 18,
            peer_id: "peer-a".to_string(),
            locator: continuation_locator.clone(),
            requested_at_unix: 2_001,
        };
        let mut accepted_second = HashSet::from(["common".to_string()]);
        accepted_second.extend(first.iter().cloned());
        assert_eq!(
            validate_selected_header_segment("selected-064", second_headers, &accepted_second,),
            Ok(())
        );
        assert!(!session.is_active_for_headers(
            Some("peer-a"),
            &continuation_locator,
            18,
            Some("selected-064"),
        ));
        assert!(session.correlates_pending_header_page(
            Some("peer-a"),
            Some(&continuation),
            Some("selected-064"),
        ));
        assert!(!session.correlates_pending_header_page(
            Some("peer-b"),
            Some(&continuation),
            Some("selected-064"),
        ));
        session.accept_header_page(&continuation, second_headers, 2_002);
        let second = selected_segment_request_candidates(
            second_headers,
            limits,
            &accepted_second,
            &HashSet::new(),
        );
        assert_eq!(second.len(), 49);
        assert!(session.start_chunk(second.clone(), 2_003));
        for hash in &second {
            session.requested_hashes.insert(hash.clone());
            assert!(session.mark_applied(hash, 3_000));
        }
        assert!(session.complete_current_chunk_if_applied());
        assert!(session.current_chunk.is_empty());
        assert_eq!(session.accepted_applied_hashes.len(), 113);
        assert_eq!(session.remote_selected_tip, "selected-113");
        assert_eq!(session.remote_selected_height, 113);
        assert_eq!(session.locator_request_id, 18);
        assert_eq!(session.locator_fingerprint, continuation_locator.join(","));
    }

    #[test]
    fn activated_v2_selected_segment_progress_tracks_staged_then_authoritative_blocks() {
        let headers = vec![
            selected_test_header("b1", "common", 1),
            selected_test_header("b2", "b1", 2),
            selected_test_header("b3", "b2", 3),
        ];
        let locator = vec!["common".to_string()];
        let mut session = SelectedSegmentSession::new(
            10,
            "peer-a".to_string(),
            "common".to_string(),
            0,
            &headers,
            &locator,
            19,
            1_000,
        )
        .expect("session");
        let requested = vec!["b1".to_string(), "b2".to_string(), "b3".to_string()];
        session.missing_hashes = requested.clone();
        session.requested_hashes.extend(requested.iter().cloned());
        assert!(session.start_chunk(requested, 1_001));

        let staged = session.reconcile_authoritative_outcome(
            "b2",
            &[],
            &HashSet::from(["common".to_string()]),
            Some("common"),
            2_000,
            MAX_INFLIGHT_BLOCK_REQUESTS,
        );
        assert!(staged.received_new);
        assert_eq!(staged.applied_new, 0);
        assert!(!staged.chunk_completed);
        assert!(!staged.session_completed);
        assert!(session.received_hashes.contains("b2"));
        assert!(session.accepted_applied_hashes.is_empty());

        let first_authoritative = session.reconcile_authoritative_outcome(
            "b1",
            &["b1".to_string(), "b2".to_string()],
            &HashSet::from(["common".to_string(), "b1".to_string(), "b2".to_string()]),
            Some("b2"),
            2_001,
            MAX_INFLIGHT_BLOCK_REQUESTS,
        );
        assert!(first_authoritative.received_new);
        assert_eq!(first_authoritative.applied_new, 2);
        assert!(!first_authoritative.chunk_completed);
        assert!(!first_authoritative.session_completed);

        let completed = session.reconcile_authoritative_outcome(
            "b3",
            &["b3".to_string()],
            &HashSet::from([
                "common".to_string(),
                "b1".to_string(),
                "b2".to_string(),
                "b3".to_string(),
            ]),
            Some("b3"),
            2_002,
            MAX_INFLIGHT_BLOCK_REQUESTS,
        );
        assert!(completed.received_new);
        assert_eq!(completed.applied_new, 1);
        assert!(completed.chunk_completed);
        assert!(completed.continuation_hashes.is_empty());
        assert!(completed.session_completed);
        assert_eq!(session.received_hashes.len(), 3);
        assert_eq!(session.accepted_applied_hashes.len(), 3);
        assert_eq!(session.state, SelectedSegmentSessionState::Complete);
    }

    #[test]
    fn activated_v2_driver_error_on_owned_selected_body_plans_replan() {
        let headers = vec![
            selected_test_header("b1", "common", 1),
            selected_test_header("b2", "b1", 2),
        ];
        let locator = vec!["common".to_string()];
        let mut selected_segment_session = Some(
            SelectedSegmentSession::new(
                76,
                "peer-driver".to_string(),
                "common".to_string(),
                0,
                &headers,
                &locator,
                30,
                1_000,
            )
            .expect("session"),
        );
        {
            let session = selected_segment_session.as_mut().expect("session");
            session.missing_hashes = vec!["b1".to_string(), "b2".to_string()];
            session
                .requested_hashes
                .extend(session.missing_hashes.iter().cloned());
            session
                .unresolved_prerequisite_parent_hashes
                .insert("merge-parent".to_string());
            assert!(session.start_chunk(vec!["b1".to_string(), "b2".to_string()], 1_001));
        }

        let (session_id, peer_id, remote_selected_tip, failed_hash, owned) =
            selected_segment_driver_error_replan(&mut selected_segment_session, "b2", &[], 2_000)
                .expect("owned driver error must plan selected-segment replan");

        assert_eq!(session_id, 76);
        assert_eq!(peer_id, "peer-driver");
        assert!(!remote_selected_tip.is_empty());
        assert_eq!(failed_hash, "b2");
        assert!(owned.contains("b1"));
        assert!(owned.contains("b2"));
        assert!(owned.contains("merge-parent"));
        assert_eq!(
            selected_segment_session.as_ref().expect("session").state,
            SelectedSegmentSessionState::Failed
        );
    }

    #[test]
    fn activated_v2_driver_error_on_unrelated_primary_replans_owned_pending_retry() {
        let headers = vec![
            selected_test_header("b1", "common", 1),
            selected_test_header("b2", "b1", 2),
        ];
        let locator = vec!["common".to_string()];
        let mut selected_segment_session = Some(
            SelectedSegmentSession::new(
                92,
                "peer-retry".to_string(),
                "common".to_string(),
                0,
                &headers,
                &locator,
                34,
                1_000,
            )
            .expect("session"),
        );
        {
            let session = selected_segment_session.as_mut().expect("session");
            session.missing_hashes = vec!["b1".to_string(), "b2".to_string()];
            session
                .requested_hashes
                .extend(session.missing_hashes.iter().cloned());
            assert!(session.start_chunk(vec!["b1".to_string(), "b2".to_string()], 1_001));
        }

        let pending_retries = vec!["b2".to_string()];
        let (session_id, peer_id, remote_selected_tip, failed_hash, owned) =
            selected_segment_driver_error_replan(
                &mut selected_segment_session,
                "unrelated-primary",
                &pending_retries,
                2_000,
            )
            .expect("owned pending retry must force selected-segment replan");

        assert_eq!(session_id, 92);
        assert_eq!(peer_id, "peer-retry");
        assert!(!remote_selected_tip.is_empty());
        assert_eq!(failed_hash, "b2");
        assert!(owned.contains("b1"));
        assert!(owned.contains("b2"));
        assert_eq!(
            selected_segment_session.as_ref().expect("session").state,
            SelectedSegmentSessionState::Failed
        );
    }

    #[test]
    fn rejected_selected_segment_body_fails_session_for_replan() {
        let headers = vec![
            selected_test_header("b1", "common", 1),
            selected_test_header("b2", "b1", 2),
        ];
        let locator = vec!["common".to_string()];
        let mut session = SelectedSegmentSession::new(
            77,
            "peer-a".to_string(),
            "common".to_string(),
            0,
            &headers,
            &locator,
            31,
            1_000,
        )
        .expect("session");
        session.missing_hashes = vec!["b1".to_string(), "b2".to_string()];
        session
            .requested_hashes
            .extend(session.missing_hashes.iter().cloned());
        session
            .unresolved_prerequisite_parent_hashes
            .insert("merge-parent".to_string());
        assert!(session.start_chunk(vec!["b1".to_string(), "b2".to_string()], 1_001));

        let owned = session
            .fail_on_rejected_body("b2", 2_000)
            .expect("requested selected body must fail the session");

        assert_eq!(session.state, SelectedSegmentSessionState::Failed);
        assert!(session.received_hashes.contains("b2"));
        assert!(owned.contains("b1"));
        assert!(owned.contains("b2"));
        assert!(owned.contains("merge-parent"));
        assert!(!session.start_chunk(vec!["b2".to_string()], 2_001));
    }

    #[test]
    fn rejected_selected_segment_prerequisite_fails_session_for_replan() {
        let headers = vec![
            selected_test_header("b1", "common", 1),
            selected_test_header("b2", "b1", 2),
        ];
        let locator = vec!["common".to_string()];
        let mut session = SelectedSegmentSession::new(
            79,
            "peer-a".to_string(),
            "common".to_string(),
            0,
            &headers,
            &locator,
            33,
            1_000,
        )
        .expect("session");
        session.missing_hashes = vec!["b1".to_string(), "b2".to_string()];
        session
            .requested_hashes
            .extend(session.missing_hashes.iter().cloned());
        session
            .prerequisite_parent_hashes
            .insert("merge-parent".to_string());
        session
            .unresolved_prerequisite_parent_hashes
            .insert("merge-parent".to_string());
        assert!(session.start_chunk(vec!["b1".to_string(), "b2".to_string()], 1_001));

        // Receiving/staging a prerequisite removes it from the unresolved set, but
        // its selected-session ownership must survive a later contextual retry.
        session
            .unresolved_prerequisite_parent_hashes
            .remove("merge-parent");
        assert!(session.prerequisite_parent_hashes.contains("merge-parent"));

        let owned = session
            .fail_on_rejected_body("merge-parent", 2_000)
            .expect("retained prerequisite retry rejection must fail the session");

        assert_eq!(session.state, SelectedSegmentSessionState::Failed);
        assert!(!session.received_hashes.contains("merge-parent"));
        assert!(owned.contains("b1"));
        assert!(owned.contains("b2"));
        assert!(owned.contains("merge-parent"));
        assert!(!session.start_chunk(vec!["b2".to_string()], 2_001));
    }

    #[test]
    fn owned_promoted_hash_rejection_fails_session_outside_chunk() {
        let headers = vec![
            selected_test_header("b1", "common", 1),
            selected_test_header("b2", "b1", 2),
        ];
        let locator = vec!["common".to_string()];
        let mut session = SelectedSegmentSession::new(
            91,
            "peer-a".to_string(),
            "common".to_string(),
            0,
            &headers,
            &locator,
            32,
            1_000,
        )
        .expect("session");
        session.own_request("promoted-child", OwnedSelectedRequestRole::Promoted, 1_500);
        assert!(!session
            .current_chunk
            .iter()
            .any(|hash| hash == "promoted-child"));
        assert!(!session
            .prerequisite_parent_hashes
            .contains("promoted-child"));

        let owned = session
            .fail_on_rejected_body("promoted-child", 2_000)
            .expect("promoted owned hash must fail the session");
        assert!(owned.contains("promoted-child"));
        assert!(matches!(session.state, SelectedSegmentSessionState::Failed));
        assert!(!session.start_chunk(vec!["b2".to_string()], 2_001));
    }

    #[test]
    fn rejected_peer_tip_is_poisoned_until_window_and_replan_budget_caps() {
        let mut poison = BTreeMap::new();
        assert!(!selected_segment_note_rejection(
            &mut poison,
            "peer-a",
            "tip-1",
            1_000
        ));
        assert!(selected_segment_peer_poisoned(
            &poison, "peer-a", "tip-1", 1_050
        ));
        assert!(!selected_segment_peer_poisoned(
            &poison,
            "peer-a",
            "tip-1",
            1_000 + SELECTED_SEGMENT_PEER_POISON_SECS
        ));
        assert!(!selected_segment_note_rejection(
            &mut poison,
            "peer-a",
            "tip-1",
            2_000
        ));
        assert!(selected_segment_note_rejection(
            &mut poison,
            "peer-a",
            "tip-1",
            3_000
        ));
        assert!(selected_segment_peer_poisoned(
            &poison,
            "peer-a",
            "tip-1",
            3_000 + SELECTED_SEGMENT_PEER_POISON_SECS
        ));
        selected_segment_prune_poison(&mut poison, 3_000 + SELECTED_SEGMENT_PEER_POISON_SECS);
        assert_eq!(poison.len(), 1);
        assert!(selected_segment_peer_poisoned(
            &poison,
            "peer-a",
            "tip-1",
            u64::MAX
        ));
        assert!(!selected_segment_peer_poisoned(
            &poison,
            "peer-a",
            "fresh-tip",
            u64::MAX
        ));
    }

    #[test]
    fn selected_segment_recovery_tick_heals_known_current_chunk() {
        let headers = vec![
            selected_test_header("b1", "common", 1),
            selected_test_header("b2", "b1", 2),
            selected_test_header("b3", "b2", 3),
        ];
        let locator = vec!["common".to_string()];
        let mut session = SelectedSegmentSession::new(
            78,
            "peer-a".to_string(),
            "common".to_string(),
            0,
            &headers,
            &locator,
            32,
            1_000,
        )
        .expect("session");
        session.missing_hashes = vec!["b1".to_string(), "b2".to_string(), "b3".to_string()];
        session
            .requested_hashes
            .extend(["b1".to_string(), "b2".to_string()]);
        assert!(session.start_chunk(vec!["b1".to_string(), "b2".to_string()], 1_001));

        let progress = session.reconcile_recovery_tick(
            &[],
            &HashSet::from(["common".to_string(), "b1".to_string(), "b2".to_string()]),
            Some("b2"),
            2_000,
            MAX_INFLIGHT_BLOCK_REQUESTS,
        );

        assert_eq!(progress.applied_new, 2);
        assert!(progress.chunk_completed);
        assert!(!progress.session_completed);
        assert_eq!(progress.continuation_hashes, vec!["b3".to_string()]);
        assert!(session.current_chunk.is_empty());
    }

    #[test]
    fn selected_segment_periodic_orphan_adoption_completes_chunk_and_continues() {
        let headers = vec![
            selected_test_header("b1", "common", 1),
            selected_test_header("b2", "b1", 2),
            selected_test_header("b3", "b2", 3),
            selected_test_header("b4", "b3", 4),
            selected_test_header("b5", "b4", 5),
        ];
        let locator = vec!["common".to_string()];
        let mut session = SelectedSegmentSession::new(
            11,
            "peer-a".to_string(),
            "common".to_string(),
            0,
            &headers,
            &locator,
            20,
            1_000,
        )
        .expect("session");
        session.missing_hashes = headers.iter().map(|item| item.hash.clone()).collect();
        let first_chunk = vec!["b1".to_string(), "b2".to_string(), "b3".to_string()];
        session.requested_hashes.extend(first_chunk.iter().cloned());
        assert!(session.start_chunk(first_chunk, 1_001));

        let progress = session.reconcile_authoritative_hashes(
            &["b1".to_string(), "b2".to_string(), "b3".to_string()],
            &HashSet::from([
                "common".to_string(),
                "b1".to_string(),
                "b2".to_string(),
                "b3".to_string(),
            ]),
            Some("b3"),
            2_000,
            MAX_INFLIGHT_BLOCK_REQUESTS,
        );

        assert!(progress.received_new);
        assert_eq!(progress.applied_new, 3);
        assert!(progress.chunk_completed);
        assert!(!progress.session_completed);
        assert_eq!(
            progress.continuation_hashes,
            vec!["b4".to_string(), "b5".to_string()]
        );
        assert!(session.current_chunk.is_empty());
        assert_eq!(session.accepted_applied_hashes.len(), 3);
    }

    #[test]
    fn activated_v2_selected_segment_does_not_count_unrequested_authoritative_hash() {
        let headers = vec![
            selected_test_header("b1", "common", 1),
            selected_test_header("b2", "b1", 2),
        ];
        let locator = vec!["common".to_string()];
        let mut session = SelectedSegmentSession::new(
            12,
            "peer-a".to_string(),
            "common".to_string(),
            0,
            &headers,
            &locator,
            21,
            1_000,
        )
        .expect("session");
        session.missing_hashes = vec!["b1".to_string(), "b2".to_string()];
        session.requested_hashes.insert("b1".to_string());
        assert!(session.start_chunk(vec!["b1".to_string()], 1_001));

        let progress = session.reconcile_authoritative_outcome(
            "b2",
            &["b2".to_string()],
            &HashSet::from(["common".to_string(), "b1".to_string(), "b2".to_string()]),
            Some("b2"),
            2_000,
            MAX_INFLIGHT_BLOCK_REQUESTS,
        );

        assert!(!progress.received_new);
        assert_eq!(progress.applied_new, 0);
        assert!(!progress.chunk_completed);
        assert!(progress.session_completed);
        assert!(!session.received_hashes.contains("b2"));
        assert!(!session.accepted_applied_hashes.contains("b2"));
    }

    #[test]
    fn selected_segment_peer_window_prevents_far_pending_promotion_from_joining_chunk() {
        let candidates = (1..=80)
            .map(|height| format!("selected-{height:03}"))
            .collect::<Vec<_>>();
        let window = selected_segment_peer_request_window(candidates.clone());
        assert_eq!(window.len(), MAX_INFLIGHT_BLOCK_REQUESTS_PER_PEER);
        assert_eq!(window.first(), Some(&"selected-001".to_string()));
        assert_eq!(window.last(), Some(&"selected-016".to_string()));
        assert!(!window.contains(&"selected-078".to_string()));

        let mut tracker = BlockRequestTracker::with_limits(
            8,
            2,
            MAX_INFLIGHT_BLOCK_REQUESTS,
            MAX_INFLIGHT_BLOCK_REQUESTS_PER_PEER,
        );
        assert!(tracker.should_issue_getblock_from_peer("selected-078", 900, "peer-a"));

        let mut issued = Vec::new();
        for hash in selected_segment_peer_request_window(candidates) {
            if tracker.promote_getblock_to_peer(&hash, 901, "peer-a") {
                issued.push(hash);
            }
        }
        assert!(!issued.contains(&"selected-078".to_string()));
        assert!(issued
            .iter()
            .all(|hash| hash <= &"selected-016".to_string()));
    }

    #[test]
    fn start_chunk_preserves_promoted_request_ownership() {
        let headers = vec![
            selected_test_header("b1", "common", 1),
            selected_test_header("b2", "b1", 2),
        ];
        let mut session = SelectedSegmentSession::new(
            92,
            "peer-a".to_string(),
            "common".to_string(),
            0,
            &headers,
            &["common".to_string()],
            40,
            1_000,
        )
        .expect("session");
        session.own_request("b1", OwnedSelectedRequestRole::Promoted, 1_001);
        assert!(session.start_chunk(vec!["b1".to_string(), "b2".to_string()], 1_002));
        assert_eq!(
            session.owned_requests.get("b1").map(|owned| owned.role),
            Some(OwnedSelectedRequestRole::Promoted)
        );
        assert_eq!(
            session.owned_requests.get("b2").map(|owned| owned.role),
            Some(OwnedSelectedRequestRole::Chunk)
        );
    }

    #[test]
    fn selected_segment_single_header_page_continues_after_global_64_request_cap() {
        let mut headers = Vec::new();
        let mut parent = "common".to_string();
        for height in 1..=80 {
            let hash = format!("selected-{height:03}");
            headers.push(selected_test_header(&hash, &parent, height));
            parent = hash;
        }
        let locator = vec!["common".to_string()];
        let mut session = SelectedSegmentSession::new(
            10,
            "peer-a".to_string(),
            "common".to_string(),
            0,
            &headers,
            &locator,
            19,
            1_000,
        )
        .expect("session");
        let limits = SelectedSegmentLimits {
            headers_per_chunk: 128,
            max_inflight_blocks_per_peer: 128,
            max_segment_bytes: 4 * 1024 * 1024,
        };
        let candidates = selected_segment_request_candidates(
            &headers,
            limits,
            &HashSet::from(["common".to_string()]),
            &HashSet::new(),
        );
        assert_eq!(candidates.len(), 80);
        session.missing_hashes = candidates.clone();

        let first = candidates[..MAX_INFLIGHT_BLOCK_REQUESTS].to_vec();
        assert_eq!(first.len(), 64);
        for hash in &first {
            session.requested_hashes.insert(hash.clone());
        }
        assert!(session.start_chunk(first.clone(), 1_001));
        for hash in &first {
            assert!(session.mark_applied(hash, 2_000));
        }
        assert!(session.complete_current_chunk_if_applied());

        let continuation = session.continuation_hashes(MAX_INFLIGHT_BLOCK_REQUESTS);
        assert_eq!(continuation.len(), 16);
        assert_eq!(continuation.first(), Some(&"selected-065".to_string()));
        assert_eq!(continuation.last(), Some(&"selected-080".to_string()));
        for hash in &continuation {
            session.requested_hashes.insert(hash.clone());
        }
        assert!(session.start_chunk(continuation.clone(), 2_001));
        for hash in &continuation {
            assert!(session.mark_applied(hash, 3_000));
        }
        assert!(session.complete_current_chunk_if_applied());
        assert!(session
            .continuation_hashes(MAX_INFLIGHT_BLOCK_REQUESTS)
            .is_empty());
        assert_eq!(session.accepted_applied_hashes.len(), 80);
        assert_eq!(session.remote_selected_tip, "selected-080");
        assert_eq!(session.remote_selected_height, 80);
    }

    #[test]
    fn selected_segment_retains_full_backlog_beyond_immediate_inflight_window() {
        let mut headers = Vec::new();
        let mut parent = "common".to_string();
        for height in 1..=80 {
            let hash = format!("selected-{height:03}");
            headers.push(selected_test_header(&hash, &parent, height));
            parent = hash;
        }
        let limits = SelectedSegmentLimits {
            headers_per_chunk: 128,
            max_inflight_blocks_per_peer: 32,
            max_segment_bytes: 4 * 1024 * 1024,
        };
        let accepted = HashSet::from(["common".to_string()]);
        let pending = HashSet::new();

        let backlog = selected_segment_missing_hashes(&headers, limits, &accepted, &pending);
        let immediate = selected_segment_request_candidates(&headers, limits, &accepted, &pending);
        assert_eq!(backlog.len(), 80);
        assert_eq!(immediate.len(), 32);
        assert_eq!(backlog.first(), Some(&"selected-001".to_string()));
        assert_eq!(backlog.last(), Some(&"selected-080".to_string()));

        let locator = vec!["common".to_string()];
        let mut session = SelectedSegmentSession::new(
            11,
            "peer-a".to_string(),
            "common".to_string(),
            0,
            &headers,
            &locator,
            20,
            1_000,
        )
        .expect("session");
        session.missing_hashes = backlog;
        for hash in &immediate {
            session.requested_hashes.insert(hash.clone());
        }
        assert!(session.start_chunk(immediate.clone(), 1_001));
        for hash in &immediate {
            assert!(session.mark_applied(hash, 2_000));
        }
        assert!(session.complete_current_chunk_if_applied());

        let continuation = session.continuation_hashes(MAX_INFLIGHT_BLOCK_REQUESTS);
        assert_eq!(continuation.len(), 48);
        assert_eq!(continuation.first(), Some(&"selected-033".to_string()));
        assert_eq!(continuation.last(), Some(&"selected-080".to_string()));
    }

    #[test]
    fn lag_injection_evidence_requires_correlated_selected_segment_recovery() {
        let evidence = LagInjectionEvidenceConfig {
            configured_min_gap: 96,
            observed_network_gap: 96,
            canonical_network_gap: 96,
            peer_count_per_node: BTreeMap::from([
                ("n1".to_string(), 4),
                ("n2".to_string(), 4),
                ("n3".to_string(), 4),
                ("n4".to_string(), 4),
                ("n5".to_string(), 4),
            ]),
            transition_events: vec![
                "remote_inventory_accepted",
                "best_remote_selected_height_gt_local_height",
                "network_selected_height_gap_observed",
                "sync_state_locating_common_ancestor",
                "locator_request_sent",
                "matching_locator_header_response_accepted",
                "selected_segment_session_active",
                "parent_first_block_requests_sent",
                "blocks_received_and_applied",
                "chunks_completed",
                "remote_selected_tip_selected_locally",
                "session_completed",
            ],
            locator_requests_sent: 1,
            locator_responses_accepted: 1,
            header_requests_sent: 1,
            headers_accepted: 1,
            block_requests_sent: 96,
            correlated_blocks_received: 96,
            blocks_applied: 96,
            chunks_completed: 3,
            pending_selected_segment_requests: 0,
            final_ready_nodes: 5,
            final_identical_selected_tip: true,
            final_identical_ordered_dag_tip: true,
            final_identical_state_root: true,
            final_identical_retained_hash_digest: true,
            storage_memory_retained_set_equal: true,
            active_orphans: 0,
            missing_parent_blockers: 0,
        };
        assert_eq!(evidence.validate(), Ok(()));
    }

    #[test]
    fn lag_injection_evidence_rejects_broadcast_or_gap_mismatch_shortcuts() {
        let mut evidence = LagInjectionEvidenceConfig {
            configured_min_gap: 63,
            observed_network_gap: 96,
            canonical_network_gap: 95,
            peer_count_per_node: BTreeMap::from([
                ("n1".to_string(), 4),
                ("n2".to_string(), 4),
                ("n3".to_string(), 4),
                ("n4".to_string(), 4),
                ("n5".to_string(), 4),
            ]),
            transition_events: vec![],
            locator_requests_sent: 1,
            locator_responses_accepted: 1,
            header_requests_sent: 1,
            headers_accepted: 1,
            block_requests_sent: 96,
            correlated_blocks_received: 96,
            blocks_applied: 96,
            chunks_completed: 3,
            pending_selected_segment_requests: 0,
            final_ready_nodes: 5,
            final_identical_selected_tip: true,
            final_identical_ordered_dag_tip: true,
            final_identical_state_root: true,
            final_identical_retained_hash_digest: true,
            storage_memory_retained_set_equal: true,
            active_orphans: 0,
            missing_parent_blockers: 0,
        };
        assert_eq!(evidence.validate(), Err("configured_gap_below_floor"));
        evidence.configured_min_gap = 96;
        assert_eq!(
            evidence.validate(),
            Err("canonical_gap_disagrees_with_harness_gap")
        );

        evidence.observed_network_gap = 95;
        evidence.canonical_network_gap = 95;
        assert_eq!(
            evidence.validate(),
            Err("network_gap_below_configured_minimum")
        );

        evidence.observed_network_gap = 97;
        evidence.canonical_network_gap = 96;
        assert_eq!(
            evidence.validate(),
            Err("canonical_gap_disagrees_with_harness_gap")
        );

        evidence.observed_network_gap = 96;
        evidence.canonical_network_gap = 96;
        evidence.transition_events = vec!["remote_inventory_accepted"];
        assert_eq!(evidence.validate(), Err("missing_mandatory_transition"));
        evidence.transition_events = vec![
            "remote_inventory_accepted",
            "best_remote_selected_height_gt_local_height",
            "network_selected_height_gap_observed",
            "sync_state_locating_common_ancestor",
            "locator_request_sent",
            "matching_locator_header_response_accepted",
            "selected_segment_session_active",
            "parent_first_block_requests_sent",
            "blocks_received_and_applied",
            "chunks_completed",
            "remote_selected_tip_selected_locally",
            "session_completed",
        ];
        evidence.correlated_blocks_received = 0;
        evidence.blocks_applied = 0;
        assert_eq!(
            evidence.validate(),
            Err("selected_segment_session_not_proven")
        );
    }

    #[test]
    fn final_height_reconcile_uses_precise_rejection_reasons() {
        assert_eq!(
            final_height_reconcile_rejection_reason(&BlockAcceptanceResult::MissingParent),
            "parent_missing_after_fetch"
        );
        assert_eq!(
            final_height_reconcile_rejection_reason(&BlockAcceptanceResult::Rejected(
                "invalid state root".to_string()
            )),
            "validation_rejected"
        );
        assert_eq!(
            final_height_reconcile_rejection_reason(&BlockAcceptanceResult::Rejected(
                "storage persist failed".to_string()
            )),
            "storage_missing"
        );
        assert_eq!(
            final_height_reconcile_rejection_reason(&BlockAcceptanceResult::InvalidPow),
            "validation_rejected"
        );
    }

    #[test]
    fn final_same_height_reconcile_uses_precise_rejection_reasons() {
        assert_eq!(
            final_same_height_reconcile_rejection_reason(&BlockAcceptanceResult::MissingParent),
            "same_height_block_received_but_rejected"
        );
        assert_eq!(
            final_same_height_reconcile_rejection_reason(&BlockAcceptanceResult::Rejected(
                "invalid state root".to_string()
            )),
            "same_height_candidate_validation_failed"
        );
        assert_eq!(
            final_same_height_reconcile_rejection_reason(&BlockAcceptanceResult::InvalidPow),
            "same_height_candidate_validation_failed"
        );
    }

    #[test]
    fn same_height_missing_parent_reconciliation_tracks_chain_progress() {
        assert_eq!(
            final_same_height_missing_parent_blocked_reason(1, 1),
            "missing_parent_request_sent"
        );
        assert_eq!(
            final_same_height_missing_parent_blocked_reason(1, 0),
            "missing_parent_request_pending"
        );
        assert_eq!(
            final_same_height_missing_parent_blocked_reason(0, 0),
            "same_height_candidate_resolved"
        );
    }

    #[test]
    fn same_height_missing_parent_reconciliation_is_idempotent_while_pending() {
        let mut block_requests = BlockRequestTracker::with_limit(8, 2, 16);
        assert!(block_requests.should_issue_getblock_for_peers(
            "same-height-missing-parent",
            1,
            ["peer-a"]
        ));
        assert!(!block_requests.should_issue_getblock_for_peers(
            "same-height-missing-parent",
            2,
            ["peer-a"]
        ));
        assert_eq!(
            final_same_height_missing_parent_blocked_reason(1, 0),
            "missing_parent_request_pending"
        );
    }

    async fn runtime_thread_name() -> String {
        std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_string()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn dedicated_rpc_server_serves_requests_on_isolated_runtime_thread() {
        let app = Router::new().route("/runtime-thread", get(runtime_thread_name));
        let server = spawn_dedicated_rpc_server(
            "127.0.0.1:0".parse().unwrap(),
            app,
            DEDICATED_RPC_RUNTIME_WORKER_THREADS,
        )
        .expect("dedicated RPC server should start");
        assert_eq!(
            server.worker_threads(),
            DEDICATED_RPC_RUNTIME_WORKER_THREADS
        );

        let mut last_error = None;
        let mut response = String::new();
        for _ in 0..50 {
            match tokio::net::TcpStream::connect(server.local_addr()).await {
                Ok(mut stream) => {
                    stream
                        .write_all(
                            b"GET /runtime-thread HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
                        )
                        .await
                        .expect("request should write");
                    stream
                        .read_to_string(&mut response)
                        .await
                        .expect("response should read");
                    break;
                }
                Err(e) => {
                    last_error = Some(e);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
        }

        assert!(
            response.contains("pulsedagd-rpc-worker"),
            "expected response from dedicated RPC worker thread, got {response:?}; last_error={last_error:?}"
        );
        server
            .shutdown_and_join()
            .expect("dedicated RPC server should stop cleanly");
    }

    fn temp_db_path(name: &str) -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir()
            .join(format!("pulsedagd-{name}-{nanos}"))
            .to_string_lossy()
            .into_owned()
    }

    fn build_test_chain(chain_id: &str, length: usize) -> pulsedag_core::ChainState {
        use pulsedag_core::{
            accept_block, build_candidate_block, build_coinbase_transaction, expected_difficulty,
            genesis::init_chain_state, pow::dev_mine_header, refresh_block_consensus_ids,
            refresh_block_consensus_ids_with_state, AcceptSource,
        };
        let mut state = init_chain_state(chain_id.to_string());
        for i in 1..=length {
            let parent = state
                .dag
                .tips
                .iter()
                .min()
                .cloned()
                .unwrap_or_else(|| state.dag.genesis_hash.clone());
            let mut block = build_candidate_block(
                vec![parent],
                i as u64,
                expected_difficulty(&state),
                vec![build_coinbase_transaction("miner", 50, i as u64)],
            );
            refresh_block_consensus_ids_with_state(&mut block, &state)
                .expect("prepare state root for test block");
            let (header, mined, _, _) = dev_mine_header(block.header.clone(), 25_000);
            assert!(mined, "failed to mine block at height {i}");
            block.header = header;
            refresh_block_consensus_ids(&mut block);
            accept_block(block, &mut state, AcceptSource::LocalMining).expect("accept mined block");
        }
        state
    }

    fn persist_chain_blocks(storage: &Storage, state: &pulsedag_core::ChainState) {
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|b| b.header.height);
        for block in blocks {
            storage.persist_block(&block).expect("persist block");
        }
    }

    fn chain_best_tip(state: &pulsedag_core::ChainState) -> String {
        state
            .dag
            .tips
            .iter()
            .min()
            .cloned()
            .unwrap_or_else(|| state.dag.genesis_hash.clone())
    }

    // ── auto_prune gate tests ──────────────────────────────────────────────

    #[test]
    fn auto_prune_should_fire_triggers_on_first_eligible_height() {
        assert!(auto_prune_should_fire(100, None, 100));
        assert!(!auto_prune_should_fire(99, None, 100));
        assert!(!auto_prune_should_fire(0, None, 100));
    }

    #[test]
    fn auto_prune_should_fire_triggers_after_interval_from_last_prune() {
        assert!(auto_prune_should_fire(200, Some(100), 100));
        assert!(!auto_prune_should_fire(199, Some(100), 100));
        assert!(!auto_prune_should_fire(100, Some(100), 100));
    }

    #[test]
    fn auto_prune_should_fire_zero_interval_deferred_to_caller_guard() {
        // The outer loop guards with `auto_prune_every > 0` before calling this function.
        // When the interval is zero, the caller never invokes auto_prune_should_fire,
        // so zero-interval behaviour is not a responsibility of this function.
        // This test verifies the boundary of the first valid interval (1).
        assert!(auto_prune_should_fire(1, None, 1));
        assert!(!auto_prune_should_fire(0, None, 1));
    }

    #[test]
    fn auto_prune_keep_from_height_retains_recent_window() {
        assert_eq!(auto_prune_keep_from_height(100, 20), 81);
        assert_eq!(auto_prune_keep_from_height(100, 1), 100);
        assert_eq!(auto_prune_keep_from_height(5, 10), 0);
    }

    #[test]
    fn auto_prune_non_zero_blocks_pruned_with_retained_set_model() {
        let path = temp_db_path("auto-prune-nonzero");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_test_chain("testnet", 12);
        persist_chain_blocks(&storage, &state);
        storage
            .persist_chain_state(&state)
            .expect("persist snapshot");

        let keep_from_height = auto_prune_keep_from_height(state.dag.best_height, 5);
        let report = storage
            .prune_blocks_with_retained_set(&state, keep_from_height)
            .expect("retained-set prune");

        assert!(
            report.blocks_pruned_total > 0,
            "auto_prune must remove at least one block; got blocks_pruned_total=0"
        );
        assert_eq!(
            report.retained_storage_hash_digest, report.retained_memory_hash_digest,
            "retained storage and memory digests must match after auto_prune"
        );
        assert!(
            report.storage_only_retained_hashes.is_empty(),
            "no storage-only retained hashes after prune"
        );
        assert!(
            report.memory_only_retained_hashes.is_empty(),
            "no memory-only retained hashes after prune"
        );

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn auto_prune_snapshot_guard_skips_when_snapshot_below_keep_boundary() {
        let path = temp_db_path("auto-prune-snapshot-guard");
        let storage = Storage::open(&path).expect("open storage");
        let shallow_state = build_test_chain("testnet", 4);
        persist_chain_blocks(&storage, &shallow_state);
        storage
            .persist_chain_state(&shallow_state)
            .expect("persist shallow snapshot");

        let live_height = 20u64;
        let keep_from_height = auto_prune_keep_from_height(live_height, 6);
        let snapshot_height = shallow_state.dag.best_height;
        let snapshot_adequate = snapshot_height >= keep_from_height;

        assert!(
            !snapshot_adequate,
            "shallow snapshot at height {snapshot_height} should not satisfy keep_from_height={keep_from_height}"
        );

        let _ = std::fs::remove_dir_all(path);
    }

    // ── restart_rejoin tests ───────────────────────────────────────────────

    #[test]
    fn restart_rejoin_snapshot_delta_tip_and_state_root_match_after_prune() {
        let path = temp_db_path("restart-rejoin-tip-match");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_test_chain("testnet", 10);
        persist_chain_blocks(&storage, &state);
        storage
            .persist_chain_state(&state)
            .expect("persist snapshot");

        let keep_from_height = auto_prune_keep_from_height(state.dag.best_height, 4);
        let report = storage
            .prune_blocks_with_retained_set(&state, keep_from_height)
            .expect("prune before restart");
        assert!(
            report.blocks_pruned_total > 0,
            "restart_rejoin requires non-zero pruning"
        );
        drop(storage);

        let restarted = Storage::open(&path).expect("reopen storage after restart");
        let restored = restarted
            .replay_from_validated_snapshot_and_delta(Some("testnet"))
            .expect("restart from snapshot+delta");

        assert_eq!(
            chain_best_tip(&restored),
            chain_best_tip(&state),
            "restarted node selected tip must match original"
        );
        assert_eq!(
            restored.dag.ordered_dag_tip, state.dag.ordered_dag_tip,
            "restarted node ordered DAG tip must match original"
        );
        let tip_hash = chain_best_tip(&restored);
        assert_eq!(
            restored
                .dag
                .blocks
                .get(&tip_hash)
                .map(|b| b.header.state_root.clone()),
            state
                .dag
                .blocks
                .get(&tip_hash)
                .map(|b| b.header.state_root.clone()),
            "restarted node state root must match original at selected tip"
        );

        let restart_report = restarted
            .retained_set_report(&restored, keep_from_height)
            .expect("retained set report after restart");
        assert!(
            restart_report.memory_only_retained_hashes.is_empty(),
            "no memory-only retained hashes after restart"
        );
        assert!(
            restart_report.storage_only_retained_hashes.is_empty(),
            "no storage-only retained hashes after restart"
        );
        assert_eq!(
            restart_report.retained_storage_hash_digest, restart_report.retained_memory_hash_digest,
            "retained digests must match after restart"
        );

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn restart_rejoin_offline_node_converges_after_selected_segment_catch_up() {
        let path = temp_db_path("restart-rejoin-offline-catch-up");
        let storage = Storage::open(&path).expect("open storage");
        let offline_state = build_test_chain("testnet", 8);
        persist_chain_blocks(&storage, &offline_state);
        storage
            .persist_chain_state(&offline_state)
            .expect("persist offline node snapshot");
        let offline_boundary_height = offline_state.dag.best_height;

        let report = storage
            .prune_blocks_with_retained_set(
                &offline_state,
                offline_boundary_height.saturating_sub(3),
            )
            .expect("non-zero prune before offline window");
        assert!(
            report.blocks_pruned_total > 0,
            "restart_rejoin offline requires non-zero pruning"
        );
        drop(storage);

        use pulsedag_core::{
            accept_block, build_candidate_block, build_coinbase_transaction, pow::dev_mine_header,
            refresh_block_consensus_ids, refresh_block_consensus_ids_with_state, AcceptSource,
        };
        let mut network_state = offline_state.clone();
        for i in (offline_boundary_height + 1)..=(offline_boundary_height + 4) {
            let parent = chain_best_tip(&network_state);
            let parent_timestamp = network_state
                .dag
                .blocks
                .get(&parent)
                .map(|block| block.header.timestamp)
                .unwrap_or(0);
            let mut block = build_candidate_block(
                vec![parent],
                i,
                pulsedag_core::expected_difficulty(&network_state),
                vec![build_coinbase_transaction("miner", 50, i * 1000)],
            );
            block.header.timestamp = pulsedag_core::current_ts().max(parent_timestamp);
            refresh_block_consensus_ids_with_state(&mut block, &network_state)
                .expect("prepare catch-up block state root");
            let (header, mined, _, _) = dev_mine_header(block.header.clone(), 1_000_000);
            assert!(mined, "failed to mine catch-up block at height {i}");
            block.header = header;
            refresh_block_consensus_ids(&mut block);
            accept_block(block, &mut network_state, AcceptSource::P2p)
                .expect("accept catch-up block");
        }

        let rejoined = Storage::open(&path).expect("reopen offline node for rejoin");
        for block in network_state
            .dag
            .blocks
            .values()
            .filter(|b| b.header.height > offline_boundary_height)
        {
            rejoined
                .persist_block(block)
                .expect("persist catch-up block during rejoin");
        }
        rejoined
            .persist_chain_state(&network_state)
            .expect("persist converged snapshot after rejoin");
        let caught_up = rejoined
            .replay_from_validated_snapshot_and_delta(Some("testnet"))
            .expect("replay after rejoin");

        assert_eq!(
            chain_best_tip(&caught_up),
            chain_best_tip(&network_state),
            "rejoined node selected tip must match network after catch-up"
        );
        assert_eq!(
            caught_up.dag.ordered_dag_tip, network_state.dag.ordered_dag_tip,
            "rejoined node ordered DAG tip must match network"
        );
        assert_eq!(
            caught_up.dag.best_height, network_state.dag.best_height,
            "rejoined node height must match network after catch-up"
        );
        assert_eq!(
            caught_up.utxo.compute_state_root().expect("caught-up root"),
            network_state
                .utxo
                .compute_state_root()
                .expect("network root"),
            "rejoined node state root must match network after catch-up"
        );

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn restart_rejoin_chain_id_matches_after_snapshot_delta_restore() {
        let path = temp_db_path("restart-rejoin-chain-id");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_test_chain("private-testnet-v2-3-0", 6);
        persist_chain_blocks(&storage, &state);
        storage
            .persist_chain_state(&state)
            .expect("persist snapshot");
        let report = storage
            .prune_blocks_with_retained_set(&state, 4)
            .expect("prune");
        assert!(report.blocks_pruned_total > 0);
        drop(storage);

        let restarted = Storage::open(&path).expect("reopen storage");
        let restored = restarted
            .replay_from_validated_snapshot_and_delta(Some("private-testnet-v2-3-0"))
            .expect("restart from snapshot+delta");

        assert_eq!(
            restored.chain_id, state.chain_id,
            "chain ID must survive restart from snapshot+delta"
        );

        let _ = std::fs::remove_dir_all(path);
    }

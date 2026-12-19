
    use std::{
        path::PathBuf,
        sync::Arc,
        time::{SystemTime, UNIX_EPOCH},
    };

    use axum::{
        extract::{Query, State},
        Json,
    };
    use pulsedag_core::types::Transaction;
    use pulsedag_core::{ChainState, SyncPhase};
    use pulsedag_p2p::{P2pHandle, P2pStatus, PeerRecoveryStatus, P2P_MODE_LIBP2P_REAL};
    use pulsedag_storage::Storage;
    use tokio::sync::RwLock;

    use crate::api::{NodeRuntimeStats, RpcStateLike};

    use super::{get_runtime_events_summary, get_runtime_status, RuntimeEventsQuery};

    #[derive(Clone)]
    struct TestState {
        chain: Arc<RwLock<ChainState>>,
        storage: Arc<Storage>,
        runtime: Arc<RwLock<NodeRuntimeStats>>,
        p2p: Option<Arc<dyn P2pHandle>>,
    }

    impl RpcStateLike for TestState {
        fn chain(&self) -> Arc<RwLock<ChainState>> {
            self.chain.clone()
        }

        fn p2p(&self) -> Option<Arc<dyn pulsedag_p2p::P2pHandle>> {
            self.p2p.clone()
        }

        fn storage(&self) -> Arc<Storage> {
            self.storage.clone()
        }

        fn runtime(&self) -> Arc<RwLock<NodeRuntimeStats>> {
            self.runtime.clone()
        }
    }

    fn temp_db_path(name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("pulsedag-{name}-{unique}"))
    }

    #[derive(Clone)]
    struct TestP2pHandle {
        status: P2pStatus,
    }

    impl P2pHandle for TestP2pHandle {
        fn broadcast_transaction(
            &self,
            _tx: &pulsedag_core::types::Transaction,
        ) -> Result<(), pulsedag_core::errors::PulseError> {
            Ok(())
        }
        fn broadcast_block(
            &self,
            _block: &pulsedag_core::types::Block,
        ) -> Result<(), pulsedag_core::errors::PulseError> {
            Ok(())
        }
        fn status(&self) -> Result<P2pStatus, pulsedag_core::errors::PulseError> {
            Ok(self.status.clone())
        }
    }

    #[tokio::test]
    async fn runtime_status_surfaces_sync_phase_coherently() {
        let path = temp_db_path("runtime-sync-phase");
        let storage = Arc::new(Storage::open(path.to_str().expect("utf8 temp path")).unwrap());
        let chain = storage
            .load_or_init_genesis("testnet-dev".to_string())
            .unwrap();
        let mut runtime = NodeRuntimeStats::default();
        runtime.last_self_audit_ok = true;
        runtime.sync_pipeline.begin_cycle(100);
        runtime.sync_pipeline.observe_headers(5, 101);
        runtime.sync_pipeline.request_blocks(5, 102);
        runtime.sync_pipeline.acquire_blocks(5);
        runtime.sync_pipeline.validate_and_apply_blocks(2, 103);

        let state = TestState {
            chain: Arc::new(RwLock::new(chain)),
            storage,
            runtime: Arc::new(RwLock::new(runtime)),
            p2p: None,
        };

        let Json(resp) = get_runtime_status(State(state)).await;
        assert!(resp.ok);
        let data = resp.data.expect("runtime status payload");
        assert_eq!(data.sync_phase, SyncPhase::ValidationApplication);
        assert_eq!(data.sync_surface_health, "active");
        assert!(data.sync_counters_coherent);
        assert_eq!(data.sync_counters.headers_discovered, 5);
        assert_eq!(data.sync_counters.blocks_requested, 5);
        assert_eq!(data.sync_counters.blocks_applied, 2);
        assert_eq!(data.sync_blocks_request_backlog, 0);
        assert_eq!(data.sync_blocks_validation_backlog, 3);
        assert_eq!(data.sync_catchup_stage, "stalled");
        assert_eq!(data.sync_lag_blocks, 3);
        assert_eq!(data.sync_lag_band, "catching_up");
        assert_eq!(data.sync_catchup_progress_bps, 4_000);
        assert!(data.sync_catchup_summary.contains("stage=stalled"));
        assert!(data.sync_recovery_reason.is_some());
    }

    #[tokio::test]
    async fn runtime_status_bounds_sync_lag_progress_and_stage_deterministically() {
        let path = temp_db_path("runtime-sync-bounds");
        let storage = Arc::new(Storage::open(path.to_str().expect("utf8 temp path")).unwrap());
        let chain = storage
            .load_or_init_genesis("testnet-dev".to_string())
            .unwrap();
        let mut runtime = NodeRuntimeStats::default();
        runtime.last_self_audit_ok = true;
        runtime.sync_pipeline.phase = SyncPhase::ValidationApplication;
        runtime.sync_pipeline.counters.blocks_requested = 1;
        runtime.sync_pipeline.counters.blocks_acquired = 1;
        runtime.sync_pipeline.counters.blocks_validated = 1;
        runtime.sync_pipeline.counters.blocks_applied = 99;

        let state = TestState {
            chain: Arc::new(RwLock::new(chain)),
            storage,
            runtime: Arc::new(RwLock::new(runtime)),
            p2p: None,
        };
        let Json(resp_a) = get_runtime_status(State(state.clone())).await;
        let Json(resp_b) = get_runtime_status(State(state)).await;
        let data_a = resp_a.data.expect("runtime status payload A");
        let data_b = resp_b.data.expect("runtime status payload B");
        assert_eq!(data_a.sync_catchup_progress_bps, 10_000);
        assert_eq!(data_a.sync_lag_blocks, 0);
        assert_eq!(data_a.sync_lag_band, "aligned");
        assert_eq!(data_a.sync_catchup_summary, data_b.sync_catchup_summary);
    }

    #[tokio::test]
    async fn runtime_status_exposes_explicit_recovery_reason_when_sync_is_degraded_or_stalled() {
        let path = temp_db_path("runtime-sync-recovery-reason");
        let storage = Arc::new(Storage::open(path.to_str().expect("utf8 temp path")).unwrap());
        let chain = storage
            .load_or_init_genesis("testnet-dev".to_string())
            .unwrap();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let mut runtime = NodeRuntimeStats::default();
        runtime.last_self_audit_ok = true;
        runtime.sync_pipeline.phase = SyncPhase::BlockAcquisition;
        runtime.sync_pipeline.counters.blocks_requested = 10;
        runtime.sync_pipeline.counters.blocks_acquired = 2;
        runtime.sync_pipeline.counters.blocks_validated = 2;
        runtime.sync_pipeline.counters.blocks_applied = 1;
        runtime.sync_pipeline.last_transition_unix = Some(now.saturating_sub(300));
        runtime.sync_pipeline.last_error = Some("peer timeout".to_string());

        let state = TestState {
            chain: Arc::new(RwLock::new(chain)),
            storage,
            runtime: Arc::new(RwLock::new(runtime)),
            p2p: None,
        };
        let Json(resp) = get_runtime_status(State(state)).await;
        let data = resp.data.expect("runtime status payload");
        assert_eq!(data.sync_catchup_stage, "degraded");
        assert_eq!(data.sync_surface_health, "degraded");
        assert_eq!(
            data.sync_recovery_reason.as_deref(),
            Some("sync error: peer timeout")
        );
    }

    #[tokio::test]
    async fn runtime_status_surfaces_p2p_mode_and_peer_health_summary() {
        let path = temp_db_path("runtime-p2p-summary");
        let storage = Arc::new(Storage::open(path.to_str().expect("utf8 temp path")).unwrap());
        let chain = storage
            .load_or_init_genesis("testnet-dev".to_string())
            .unwrap();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let p2p_status = P2pStatus {
            chain_id: "testnet-dev".into(),
            mode: P2P_MODE_LIBP2P_REAL.to_string(),
            peer_id: "self".into(),
            listening: vec![],
            connected_peers: vec!["peer-a".into()],
            topics: vec![],
            mdns: false,
            kademlia: true,
            broadcasted_messages: 0,
            publish_attempts: 0,
            seen_message_ids: 0,
            queued_messages: 0,
            queued_block_messages: 0,
            queued_non_block_messages: 0,
            queue_max_depth: 0,
            dequeued_block_messages: 0,
            dequeued_non_block_messages: 0,
            queue_block_priority_picks: 0,
            queue_priority_tx_lane_picks: 0,
            queue_standard_tx_lane_picks: 0,
            queue_non_block_fair_picks: 0,
            queue_starvation_relief_picks: 0,
            queue_backpressure_drops: 0,
            inbound_messages: 0,
            runtime_started: true,
            runtime_mode_detail: "swarm-poll-loop-real".into(),
            swarm_events_seen: 0,
            subscriptions_active: 0,
            remote_sync_subscribed_peer_ids: vec![],
            remote_sync_subscription_events_total: 0,
            remote_sync_unsubscription_events_total: 0,
            last_message_kind: None,
            last_swarm_event: None,
            per_topic_publishes: std::collections::HashMap::new(),
            inbound_decode_failed: 0,
            inbound_chain_mismatch_dropped: 0,
            inbound_duplicates_suppressed: 0,
            outbound_duplicates_suppressed: 0,
            inv_blocks_received: 0,
            inv_hashes_known: 0,
            inv_hashes_requested: 0,
            header_requests_received: 0,
            header_requests_sent: 0,
            headers_received: 0,
            headers_sent: 0,
            headers_announced: 0,
            dependency_fetches_scheduled: 0,
            parent_first_fetches: 0,
            relay_loop_prevented: 0,
            seen_cache_ttl_secs: 120,
            recovery_rebroadcast_ttl_secs: 8,
            max_inventory_length: 512,
            max_request_fanout: 64,
            tx_inbound_received: 0,
            tx_inbound_accepted: 0,
            tx_inbound_duplicate: 0,
            tx_inbound_invalid: 0,
            tx_relayed: 0,
            tx_relay_suppressed_budget: 0,
            tx_relay_suppressed_duplicate: 0,
            tx_outbound_duplicates_suppressed: 0,
            tx_outbound_first_seen_relayed: 0,
            tx_outbound_recovery_relayed: 0,
            tx_outbound_priority_relayed: 0,
            tx_outbound_budget_suppressed: 0,
            tx_outbound_recovery_budget_suppressed: 0,
            block_outbound_duplicates_suppressed: 0,
            block_outbound_first_seen_relayed: 0,
            block_outbound_recovery_relayed: 0,
            last_drop_reason: None,
            peer_reconnect_attempts: 5,
            peer_recovery_success_count: 1,
            last_peer_recovery_unix: Some(now.saturating_sub(3)),
            peer_cooldown_suppressed_count: 2,
            peer_flap_suppressed_count: 1,
            peer_message_rate_limited_count: 0,
            peer_effective_count: 0,
            peer_min_target_missed_total: 0,
            peer_min_target_reconnect_attempt_total: 0,
            peer_min_target_reconnect_success_total: 0,
            peer_below_target_duration_seconds: 0,
            peer_below_target_blocked_reason: None,
            peer_recovery_state: "healthy".into(),
            peer_cooldown_bypassed_for_connectivity_total: 0,
            peer_rate_limit_recovery_suppressed_total: 0,
            peer_rate_limit_by_kind_total: Default::default(),
            peer_suppressed_dial_count: 0,
            peers_under_cooldown: 1,
            peers_under_flap_guard: 1,
            peer_lifecycle_healthy: 1,
            peer_lifecycle_watch: 0,
            peer_lifecycle_degraded: 0,
            peer_lifecycle_cooldown: 0,
            peer_lifecycle_recovering: 1,
            peer_retention_active_total: 1,
            peer_retention_recovering_total: 1,
            peer_retention_cooldown_total: 0,
            peer_sync_eligible_total: 1,
            peer_sync_suppressed_total: 0,
            degraded_mode: "normal".into(),
            connection_shaping_active: true,
            peer_recovery: vec![
                PeerRecoveryStatus {
                    chain_id: Some("testnet-dev".into()),
                    chain_id_compatible: true,
                    last_activity_unix: Some(now),
                    peer_id: "healthy".into(),
                    score: 100,
                    fail_streak: 0,
                    lifecycle_tier: "healthy".into(),
                    recovery_tier: "steady".into(),
                    recovery_reason: None,
                    connected: true,
                    last_seen_unix: Some(now),
                    last_successful_connect_unix: Some(now),
                    next_retry_unix: 0,
                    reconnect_attempts: 0,
                    recovery_success_count: 0,
                    last_recovery_unix: Some(now.saturating_sub(3)),
                    recent_failures_unix: vec![],
                    cooldown_suppressed_count: 0,
                    flap_suppressed_count: 0,
                    flap_events: 0,
                    suppression_until_unix: None,
                    last_error: None,
                    last_error_unix: None,
                    last_error_source: None,
                    health_states: vec!["connected".into(), "eligible_for_sync".into()],
                    eligible_for_sync: true,
                    last_successful_block_unix: None,
                    last_rate_limited_unix: None,
                    score_components: Default::default(),
                    connection_age_secs: Some(0),
                },
                PeerRecoveryStatus {
                    chain_id: Some("testnet-dev".into()),
                    chain_id_compatible: true,
                    last_activity_unix: Some(now),
                    peer_id: "recovering".into(),
                    score: 60,
                    fail_streak: 1,
                    lifecycle_tier: "recovering".into(),
                    recovery_tier: "assisted".into(),
                    recovery_reason: Some("peer is disconnected".into()),
                    connected: false,
                    last_seen_unix: Some(now.saturating_sub(100)),
                    last_successful_connect_unix: Some(now.saturating_sub(200)),
                    next_retry_unix: now.saturating_add(50),
                    reconnect_attempts: 4,
                    recovery_success_count: 1,
                    last_recovery_unix: Some(now.saturating_sub(40)),
                    recent_failures_unix: vec![now.saturating_sub(20)],
                    cooldown_suppressed_count: 2,
                    flap_suppressed_count: 1,
                    flap_events: 2,
                    suppression_until_unix: Some(now.saturating_add(10)),
                    last_error: None,
                    last_error_unix: None,
                    last_error_source: None,
                    health_states: vec!["connected".into(), "eligible_for_sync".into()],
                    eligible_for_sync: true,
                    last_successful_block_unix: None,
                    last_rate_limited_unix: None,
                    score_components: Default::default(),
                    connection_age_secs: Some(0),
                },
            ],
            sync_candidates: vec![],
            selected_sync_peer: Some("peer-a".into()),
            connection_slot_budget: 8,
            connected_slots_in_use: 1,
            available_connection_slots: 7,
            sync_selection_sticky_until_unix: Some(now.saturating_add(30)),
            topology_bucket_count: 8,
            topology_distinct_buckets: 1,
            topology_dominant_bucket_share_bps: 10_000,
            topology_diversity_score_bps: 625,
            blocks_requested: 0,
            blocks_received: 0,
            invalid_blocks_received: 0,
            orphan_blocks_received: 0,
            duplicate_blocks_received: 0,
            peer_penalties: 0,
            active_connections_by_peer: std::collections::HashMap::new(),
            active_connection_total: 0,
            last_connection_established_peer: None,
            last_connection_closed_peer: None,
            last_connection_closed_remaining_count: None,
            last_outgoing_connection_error_peer: None,
            last_incoming_connection_error_peer: None,
            last_dial_error: None,
            last_disconnect_reason: None,
            last_peer_state_transition: None,
            bootstrap_dial_attempts: 0,
            bootstrap_dial_successes: 0,
            bootstrap_dial_failures: 0,
            bootstrap_connected_peer_ids: vec![],
            bootnodes_configured: Vec::new(),
            bootnodes_connected: Vec::new(),
            pending_bootnode_dials: Vec::new(),
            bootnode_redial_attempts: 0,
            bootnode_redial_successes: 0,
            bootnode_redial_failures: 0,
            bootnode_reconnect_scheduled_total: 0,
            bootnode_reconnect_skipped_cooldown_total: 0,
            bootnode_reconnect_forced_from_cooldown_total: 0,
            bootnode_reconnect_success_total: 0,
            isolated_bootnode_reconnect_active: false,
            peer_zero_count_duration_seconds: 0,
            peer_zero_reconnect_attempt_total: 0,
            peer_zero_reconnect_success_total: 0,
            peer_reconnect_suppressed_by_cooldown_total: 0,
            peer_reconnect_suppressed_by_rate_limit_total: 0,
            peer_min_target_recovered_total: 0,
            last_peer_reconnect_blocked_reason: None,
            bootnode_next_redial_at: std::collections::HashMap::new(),
            bootnode_redial_backoff_secs: std::collections::HashMap::new(),
            last_bootnode_dial_error: None,
            gossipsub_peer_count: 0,
            subscribed_topics: Vec::new(),
            connection_established_total: 0,
            connection_closed_total: 0,
            last_connection_closed_reason: None,
            disconnect_reason_counts: std::collections::HashMap::new(),
            peer_lifecycle_event_counters: std::collections::HashMap::new(),
            last_error_by_peer: std::collections::HashMap::new(),
            inbound_peer_final_state: Vec::new(),
            outbound_peer_final_state: Vec::new(),
            asymmetric_connectivity_diagnostics: Vec::new(),
            inbound_connections_not_counted: 0,
            bootnode_peer_accounting_mismatch: false,
            bootnode_inbound_peers_counted: 0,
            bootnode_inbound_connections_seen_total: 0,
            bootnode_inbound_not_promoted_total: 0,
            private_topology_asymmetric_peer_count_total: 0,
            peer_reports_connected_to_bootnode_but_bootnode_reports_zero_total: 0,
            p2p_identity_path: None,
            p2p_identity_loaded_existing: false,
            p2p_identity_created_new: false,
            p2p_peer_id_changed_since_previous_start: false,
            configured_bootnode_peer_ids: Vec::new(),
            ..P2pStatus::default()
        };
        let state = TestState {
            chain: Arc::new(RwLock::new(chain)),
            storage,
            runtime: Arc::new(RwLock::new(NodeRuntimeStats::default())),
            p2p: Some(Arc::new(TestP2pHandle { status: p2p_status })),
        };

        let Json(resp) = get_runtime_status(State(state)).await;
        let data = resp.data.expect("runtime status data");
        assert!(data.p2p_connected_peers_are_real_network);
        assert_eq!(data.p2p_peer_health_healthy, 1);
        assert_eq!(data.p2p_peer_health_degraded, 0);
        assert_eq!(data.p2p_peer_health_recovering, 1);
        assert_eq!(data.p2p_peer_health_total, 2);
        assert!(data.p2p_peer_health_counters_coherent);
        assert_eq!(data.p2p_surface_health, "degraded");
    }

    #[tokio::test]
    async fn runtime_status_surfaces_mempool_pressure_and_relay_visibility_metrics() {
        let path = temp_db_path("runtime-mempool-relay-metrics");
        let storage = Arc::new(Storage::open(path.to_str().expect("utf8 temp path")).unwrap());
        let mut chain = storage
            .load_or_init_genesis("testnet-dev".to_string())
            .unwrap();
        chain.mempool.max_transactions = 4;
        chain.mempool.max_orphans = 3;
        chain.mempool.transactions.insert(
            "tx-1".into(),
            Transaction {
                txid: "tx-1".into(),
                version: 1,
                inputs: vec![],
                outputs: vec![],
                fee: 1,
                nonce: 1,
            },
        );
        chain.mempool.transactions.insert(
            "tx-2".into(),
            Transaction {
                txid: "tx-2".into(),
                version: 1,
                inputs: vec![],
                outputs: vec![],
                fee: 2,
                nonce: 2,
            },
        );
        chain.mempool.orphan_transactions.insert(
            "orphan-1".into(),
            Transaction {
                txid: "orphan-1".into(),
                version: 1,
                inputs: vec![],
                outputs: vec![],
                fee: 0,
                nonce: 3,
            },
        );
        chain.mempool.counters.accepted_total = 7;
        chain.mempool.counters.rejected_total = 3;
        chain.mempool.counters.rejected_low_priority_total = 2;
        chain.mempool.counters.evicted_total = 1;
        chain.mempool.counters.pressure_events_total = 4;
        chain.mempool.counters.reconcile_runs_total = 5;
        chain.mempool.counters.reconcile_removed_total = 2;
        chain.mempool.counters.orphaned_total = 6;
        chain.mempool.counters.orphan_promoted_total = 4;
        chain.mempool.counters.orphan_dropped_total = 1;
        chain.mempool.counters.orphan_pruned_total = 1;

        let p2p_status = P2pStatus {
            chain_id: "testnet-dev".into(),
            mode: P2P_MODE_LIBP2P_REAL.to_string(),
            peer_id: "self".into(),
            listening: vec![],
            connected_peers: vec!["peer-a".into()],
            topics: vec![],
            mdns: false,
            kademlia: true,
            broadcasted_messages: 0,
            publish_attempts: 0,
            seen_message_ids: 0,
            queued_messages: 0,
            queued_block_messages: 0,
            queued_non_block_messages: 0,
            queue_max_depth: 0,
            dequeued_block_messages: 0,
            dequeued_non_block_messages: 0,
            queue_block_priority_picks: 0,
            queue_priority_tx_lane_picks: 0,
            queue_standard_tx_lane_picks: 0,
            queue_non_block_fair_picks: 0,
            queue_starvation_relief_picks: 0,
            queue_backpressure_drops: 0,
            inbound_messages: 0,
            runtime_started: true,
            runtime_mode_detail: "swarm-poll-loop-real".into(),
            swarm_events_seen: 0,
            subscriptions_active: 0,
            remote_sync_subscribed_peer_ids: vec![],
            remote_sync_subscription_events_total: 0,
            remote_sync_unsubscription_events_total: 0,
            last_message_kind: None,
            last_swarm_event: None,
            per_topic_publishes: std::collections::HashMap::new(),
            inbound_decode_failed: 0,
            inbound_chain_mismatch_dropped: 0,
            inbound_duplicates_suppressed: 2,
            outbound_duplicates_suppressed: 0,
            inv_blocks_received: 0,
            inv_hashes_known: 0,
            inv_hashes_requested: 0,
            header_requests_received: 0,
            header_requests_sent: 0,
            headers_received: 0,
            headers_sent: 0,
            headers_announced: 0,
            dependency_fetches_scheduled: 0,
            parent_first_fetches: 0,
            relay_loop_prevented: 0,
            seen_cache_ttl_secs: 120,
            recovery_rebroadcast_ttl_secs: 8,
            max_inventory_length: 512,
            max_request_fanout: 64,
            tx_inbound_received: 0,
            tx_inbound_accepted: 0,
            tx_inbound_duplicate: 0,
            tx_inbound_invalid: 0,
            tx_relayed: 0,
            tx_relay_suppressed_budget: 0,
            tx_relay_suppressed_duplicate: 0,
            tx_outbound_duplicates_suppressed: 3,
            tx_outbound_first_seen_relayed: 9,
            tx_outbound_recovery_relayed: 2,
            tx_outbound_priority_relayed: 1,
            tx_outbound_budget_suppressed: 3,
            tx_outbound_recovery_budget_suppressed: 0,
            block_outbound_duplicates_suppressed: 2,
            block_outbound_first_seen_relayed: 5,
            block_outbound_recovery_relayed: 1,
            last_drop_reason: None,
            peer_reconnect_attempts: 0,
            peer_recovery_success_count: 0,
            last_peer_recovery_unix: None,
            peer_cooldown_suppressed_count: 0,
            peer_flap_suppressed_count: 0,
            peer_message_rate_limited_count: 0,
            peer_effective_count: 0,
            peer_min_target_missed_total: 0,
            peer_min_target_reconnect_attempt_total: 0,
            peer_min_target_reconnect_success_total: 0,
            peer_below_target_duration_seconds: 0,
            peer_below_target_blocked_reason: None,
            peer_recovery_state: "healthy".into(),
            peer_cooldown_bypassed_for_connectivity_total: 0,
            peer_rate_limit_recovery_suppressed_total: 0,
            peer_rate_limit_by_kind_total: Default::default(),
            peer_suppressed_dial_count: 0,
            peers_under_cooldown: 0,
            peers_under_flap_guard: 0,
            peer_lifecycle_healthy: 0,
            peer_lifecycle_watch: 0,
            peer_lifecycle_degraded: 0,
            peer_lifecycle_cooldown: 0,
            peer_lifecycle_recovering: 0,
            peer_retention_active_total: 0,
            peer_retention_recovering_total: 0,
            peer_retention_cooldown_total: 0,
            peer_sync_eligible_total: 0,
            peer_sync_suppressed_total: 0,
            degraded_mode: "unknown".into(),
            connection_shaping_active: true,
            peer_recovery: vec![],
            sync_candidates: vec![],
            selected_sync_peer: None,
            connection_slot_budget: 8,
            connected_slots_in_use: 0,
            available_connection_slots: 8,
            sync_selection_sticky_until_unix: None,
            topology_bucket_count: 8,
            topology_distinct_buckets: 1,
            topology_dominant_bucket_share_bps: 10_000,
            topology_diversity_score_bps: 625,
            blocks_requested: 0,
            blocks_received: 0,
            invalid_blocks_received: 0,
            orphan_blocks_received: 0,
            duplicate_blocks_received: 0,
            peer_penalties: 0,
            active_connections_by_peer: std::collections::HashMap::new(),
            active_connection_total: 0,
            last_connection_established_peer: None,
            last_connection_closed_peer: None,
            last_connection_closed_remaining_count: None,
            last_outgoing_connection_error_peer: None,
            last_incoming_connection_error_peer: None,
            last_dial_error: None,
            last_disconnect_reason: None,
            last_peer_state_transition: None,
            bootstrap_dial_attempts: 0,
            bootstrap_dial_successes: 0,
            bootstrap_dial_failures: 0,
            bootstrap_connected_peer_ids: vec![],
            bootnodes_configured: Vec::new(),
            bootnodes_connected: Vec::new(),
            pending_bootnode_dials: Vec::new(),
            bootnode_redial_attempts: 0,
            bootnode_redial_successes: 0,
            bootnode_redial_failures: 0,
            bootnode_reconnect_scheduled_total: 0,
            bootnode_reconnect_skipped_cooldown_total: 0,
            bootnode_reconnect_forced_from_cooldown_total: 0,
            bootnode_reconnect_success_total: 0,
            isolated_bootnode_reconnect_active: false,
            peer_zero_count_duration_seconds: 0,
            peer_zero_reconnect_attempt_total: 0,
            peer_zero_reconnect_success_total: 0,
            peer_reconnect_suppressed_by_cooldown_total: 0,
            peer_reconnect_suppressed_by_rate_limit_total: 0,
            peer_min_target_recovered_total: 0,
            last_peer_reconnect_blocked_reason: None,
            bootnode_next_redial_at: std::collections::HashMap::new(),
            bootnode_redial_backoff_secs: std::collections::HashMap::new(),
            last_bootnode_dial_error: None,
            gossipsub_peer_count: 0,
            subscribed_topics: Vec::new(),
            connection_established_total: 0,
            connection_closed_total: 0,
            last_connection_closed_reason: None,
            disconnect_reason_counts: std::collections::HashMap::new(),
            peer_lifecycle_event_counters: std::collections::HashMap::new(),
            last_error_by_peer: std::collections::HashMap::new(),
            inbound_peer_final_state: Vec::new(),
            outbound_peer_final_state: Vec::new(),
            asymmetric_connectivity_diagnostics: Vec::new(),
            inbound_connections_not_counted: 0,
            bootnode_peer_accounting_mismatch: false,
            bootnode_inbound_peers_counted: 0,
            bootnode_inbound_connections_seen_total: 0,
            bootnode_inbound_not_promoted_total: 0,
            private_topology_asymmetric_peer_count_total: 0,
            peer_reports_connected_to_bootnode_but_bootnode_reports_zero_total: 0,
            p2p_identity_path: None,
            p2p_identity_loaded_existing: false,
            p2p_identity_created_new: false,
            p2p_peer_id_changed_since_previous_start: false,
            configured_bootnode_peer_ids: Vec::new(),
            ..P2pStatus::default()
        };
        let state = TestState {
            chain: Arc::new(RwLock::new(chain)),
            storage,
            runtime: Arc::new(RwLock::new(NodeRuntimeStats::default())),
            p2p: Some(Arc::new(TestP2pHandle { status: p2p_status })),
        };

        let Json(resp) = get_runtime_status(State(state)).await;
        let data = resp.data.expect("runtime status data");
        assert_eq!(data.mempool_transactions, 2);
        assert_eq!(data.mempool_orphan_transactions, 1);
        assert_eq!(data.mempool_pending_transactions, 3);
        assert_eq!(data.mempool_capacity_remaining_transactions, 2);
        assert_eq!(data.mempool_pressure_bps, 5_000);
        assert_eq!(data.mempool_orphan_pressure_bps, 3_333);
        assert_eq!(data.mempool_pressure_tier, "normal");
        assert_eq!(data.mempool_orphan_pressure_tier, "normal");
        assert!(!data.mempool_backpressure_active);
        assert_eq!(data.mempool_backpressure_signal, "none");
        assert_eq!(data.mempool_surface_health, "normal");
        assert_eq!(data.mempool_admitted_total, 7);
        assert_eq!(data.mempool_rejected_total, 3);
        assert_eq!(data.mempool_rejected_low_priority_total, 2);
        assert_eq!(data.mempool_evicted_total, 1);
        assert_eq!(data.mempool_pressure_events_total, 4);
        assert_eq!(data.mempool_reconcile_runs_total, 5);
        assert_eq!(data.mempool_reconcile_removed_total, 2);
        assert_eq!(data.mempool_orphaned_total, 6);
        assert_eq!(data.mempool_orphan_promoted_total, 4);
        assert_eq!(data.mempool_orphan_dropped_total, 1);
        assert_eq!(data.mempool_orphan_pruned_total, 1);
        assert_eq!(data.p2p_tx_relay_total_events, 15);
        assert_eq!(data.p2p_tx_relay_duplicate_ratio_bps, 2_000);
        assert_eq!(data.p2p_tx_relay_budget_suppression_ratio_bps, 2_000);
        assert_eq!(data.p2p_block_relay_total_events, 8);
        assert_eq!(data.p2p_block_relay_duplicate_ratio_bps, 2_500);
    }

    #[tokio::test]
    async fn runtime_status_mempool_backpressure_signals_are_explicit_and_stable() {
        let path = temp_db_path("runtime-mempool-backpressure-signals");
        let storage = Arc::new(Storage::open(path.to_str().expect("utf8 temp path")).unwrap());
        let mut chain = storage
            .load_or_init_genesis("testnet-dev".to_string())
            .unwrap();
        chain.mempool.max_transactions = 4;
        chain.mempool.max_orphans = 3;
        for i in 0..4 {
            let txid = format!("tx-{i}");
            chain.mempool.transactions.insert(
                txid.clone(),
                Transaction {
                    txid,
                    version: 1,
                    inputs: vec![],
                    outputs: vec![],
                    fee: i as u64,
                    nonce: i as u64,
                },
            );
        }
        chain.mempool.orphan_transactions.insert(
            "orphan-1".into(),
            Transaction {
                txid: "orphan-1".into(),
                version: 1,
                inputs: vec![],
                outputs: vec![],
                fee: 0,
                nonce: 9,
            },
        );
        chain.mempool.orphan_transactions.insert(
            "orphan-2".into(),
            Transaction {
                txid: "orphan-2".into(),
                version: 1,
                inputs: vec![],
                outputs: vec![],
                fee: 0,
                nonce: 10,
            },
        );
        let state = TestState {
            chain: Arc::new(RwLock::new(chain)),
            storage,
            runtime: Arc::new(RwLock::new(NodeRuntimeStats::default())),
            p2p: None,
        };

        let Json(resp_a) = get_runtime_status(State(state.clone())).await;
        let a = resp_a.data.expect("runtime status data");
        let Json(resp_b) = get_runtime_status(State(state)).await;
        let b = resp_b.data.expect("runtime status data");

        assert_eq!(a.mempool_pressure_tier, "saturated");
        assert_eq!(a.mempool_orphan_pressure_tier, "elevated");
        assert_eq!(a.mempool_surface_health, "saturated");
        assert!(a.mempool_backpressure_active);
        assert_eq!(a.mempool_backpressure_signal, "at_capacity");
        assert_eq!(a.mempool_backpressure_signal, b.mempool_backpressure_signal);
        assert_eq!(a.mempool_backpressure_active, b.mempool_backpressure_active);
    }

    #[tokio::test]
    async fn runtime_status_tx_propagation_coherence_and_reasons_are_explicit() {
        let path = temp_db_path("runtime-tx-propagation-coherence");
        let storage = Arc::new(Storage::open(path.to_str().expect("utf8 temp path")).unwrap());
        let chain = storage
            .load_or_init_genesis("testnet-dev".to_string())
            .unwrap();
        let mut runtime = NodeRuntimeStats::default();
        runtime.last_self_audit_ok = true;
        runtime.tx_inbound_total = 8;
        runtime.tx_inbound_accepted_total = 3;
        runtime.tx_inbound_dropped_total = 5;
        runtime.tx_inbound_rejected_total = 2;
        runtime.dropped_p2p_txs = 5;
        runtime.dropped_p2p_txs_duplicate_mempool = 2;
        runtime.dropped_p2p_txs_duplicate_confirmed = 1;
        runtime.dropped_p2p_txs_accept_failed = 1;
        runtime.dropped_p2p_txs_persist_failed = 1;
        runtime.tx_rebroadcast_attempts = 2;
        runtime.tx_rebroadcast_success = 1;
        runtime.tx_rebroadcast_failed = 1;
        runtime.tx_drop_reasons = vec![
            "txid=tx-a reason=duplicate_mempool".to_string(),
            "txid=tx-b reason=accept_failed error=fee too low".to_string(),
            "txid=tx-c reason=persist_failed error=io unavailable".to_string(),
        ];
        runtime.last_tx_drop_reason = Some("persist_failed".to_string());
        runtime.last_tx_drop_txid = Some("tx-c".to_string());
        runtime.last_tx_rebroadcast_error = Some("publish queue backpressure".to_string());

        let state = TestState {
            chain: Arc::new(RwLock::new(chain)),
            storage,
            runtime: Arc::new(RwLock::new(runtime)),
            p2p: None,
        };

        let Json(resp) = get_runtime_status(State(state)).await;
        let data = resp.data.expect("runtime status data");
        assert!(data.tx_inbound_counters_coherent);
        assert_eq!(data.tx_inbound_counter_delta, 0);
        assert!(data.tx_drop_reason_counters_coherent);
        assert_eq!(data.tx_drop_reason_counter_delta, 0);
        assert!(data.tx_rebroadcast_outcomes_coherent);
        assert_eq!(data.tx_rebroadcast_outcome_counter_delta, 0);
        assert_eq!(data.tx_propagation_health, "degraded");
        assert_eq!(data.node_runtime_surface_health, "healthy");
        assert_eq!(data.last_tx_drop_reason.as_deref(), Some("persist_failed"));
        assert_eq!(data.last_tx_drop_txid.as_deref(), Some("tx-c"));
        assert_eq!(
            data.last_tx_rebroadcast_error.as_deref(),
            Some("publish queue backpressure")
        );
        assert!(data
            .tx_drop_reasons
            .iter()
            .any(|entry| entry.contains("reason=duplicate_mempool")));
        assert!(data
            .tx_drop_reasons
            .iter()
            .any(|entry| entry.contains("reason=accept_failed")));
        assert!(data
            .tx_drop_reasons
            .iter()
            .any(|entry| entry.contains("reason=persist_failed")));
    }

    #[tokio::test]
    async fn runtime_status_surfaces_external_mining_diagnostics_without_regression() {
        let path = temp_db_path("runtime-mining-diagnostics");
        let storage = Arc::new(Storage::open(path.to_str().expect("utf8 temp path")).unwrap());
        let chain = storage
            .load_or_init_genesis("testnet-dev".to_string())
            .unwrap();
        let mut runtime = NodeRuntimeStats::default();
        runtime.accepted_mined_blocks = 4;
        runtime.rejected_mined_blocks = 3;
        runtime.external_mining_templates_emitted = 7;
        runtime.external_mining_templates_invalidated = 2;
        runtime.external_mining_stale_work_detected = 5;
        runtime.external_mining_submit_accepted = 4;
        runtime.external_mining_submit_rejected = 3;
        runtime.external_mining_rejected_invalid_pow = 2;
        runtime.external_mining_rejected_stale_template = 1;
        runtime.external_mining_rejected_unknown_template = 0;
        runtime.external_mining_rejected_submit_block_error = 0;
        runtime.external_mining_rejected_duplicate_block = 0;
        runtime.external_mining_rejected_invalid_block = 0;
        runtime.external_mining_rejected_chain_id_mismatch = 0;
        runtime.external_mining_rejected_internal_error = 0;
        runtime.external_mining_rejected_storage_error = 0;
        runtime.external_mining_last_template_id = Some("tpl-007".to_string());
        runtime.external_mining_last_rejection_kind = Some("invalid_pow".to_string());
        runtime.external_mining_last_rejection_reason =
            Some("submitted block does not satisfy randomx policy".to_string());
        runtime.external_mining_last_invalid_pow_reason = Some("score=9999 target=100".to_string());

        let state = TestState {
            chain: Arc::new(RwLock::new(chain)),
            storage,
            runtime: Arc::new(RwLock::new(runtime)),
            p2p: None,
        };

        let Json(resp) = get_runtime_status(State(state)).await;
        assert!(resp.ok);
        let data = resp.data.expect("runtime status data");
        assert_eq!(data.accepted_mined_blocks, 4);
        assert_eq!(data.rejected_mined_blocks, 3);
        assert_eq!(data.external_mining_templates_emitted, 7);
        assert_eq!(data.external_mining_templates_invalidated, 2);
        assert_eq!(data.external_mining_stale_work_detected, 5);
        assert_eq!(data.external_mining_submit_accepted, 4);
        assert_eq!(data.external_mining_submit_rejected, 3);
        assert_eq!(data.external_mining_submit_total, 7);
        assert_eq!(data.external_mining_submit_outcome_total, 7);
        assert!(data.external_mining_submit_outcome_counters_coherent);
        assert_eq!(data.external_mining_submit_outcome_counter_delta, 0);
        assert_eq!(data.external_mining_rejected_invalid_pow, 2);
        assert_eq!(data.external_mining_rejected_stale_template, 1);
        assert_eq!(data.external_mining_rejected_duplicate_block, 0);
        assert_eq!(data.external_mining_rejected_invalid_block, 0);
        assert_eq!(data.external_mining_rejected_chain_id_mismatch, 0);
        assert_eq!(data.external_mining_rejected_internal_error, 0);
        assert_eq!(data.external_mining_rejection_reason_total, 3);
        assert!(data.external_mining_rejection_counters_coherent);
        assert_eq!(data.external_mining_rejection_counter_delta, 0);
        assert_eq!(data.external_mining_stale_work_submit_rejections, 1);
        assert_eq!(data.external_mining_stale_work_template_invalidations, 4);
        assert_eq!(data.external_mining_template_health, "watch");
        assert_eq!(data.external_mining_template_stale_submit_ratio_bps, 1428);
        assert_eq!(data.external_mining_worker_efficiency_bps, 5714);
        assert_eq!(data.external_mining_stale_efficiency_bps, 8000);
        assert_eq!(data.external_mining_template_usefulness_bps, 5714);
        assert!(data
            .external_mining_template_rollup
            .contains("template_health=watch"));
        assert!(data
            .external_mining_template_rollup
            .contains("worker_efficiency_bps=5714"));
        assert_eq!(data.external_mining_surface_health, "degraded");
        assert_eq!(
            data.external_mining_last_template_id.as_deref(),
            Some("tpl-007")
        );
        assert_eq!(
            data.external_mining_last_rejection_kind.as_deref(),
            Some("invalid_pow")
        );
        assert!(data
            .external_mining_last_rejection_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("randomx")));
        assert!(data
            .external_mining_last_invalid_pow_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("score=9999")));
    }

    #[tokio::test]
    async fn runtime_status_flags_external_mining_counter_incoherence() {
        let path = temp_db_path("runtime-mining-counter-incoherence");
        let storage = Arc::new(Storage::open(path.to_str().unwrap()).expect("storage"));
        let chain = storage
            .load_or_init_genesis("testnet-dev".to_string())
            .expect("genesis");

        let mut runtime = NodeRuntimeStats::default();
        runtime.accepted_mined_blocks = 5;
        runtime.rejected_mined_blocks = 2;
        runtime.external_mining_submit_accepted = 4;
        runtime.external_mining_submit_rejected = 1;
        runtime.external_mining_rejected_invalid_pow = 1;
        runtime.external_mining_rejected_stale_template = 0;
        runtime.external_mining_rejected_unknown_template = 0;
        runtime.external_mining_rejected_submit_block_error = 0;
        runtime.external_mining_rejected_duplicate_block = 0;
        runtime.external_mining_rejected_invalid_block = 0;
        runtime.external_mining_rejected_chain_id_mismatch = 0;
        runtime.external_mining_rejected_internal_error = 0;
        runtime.external_mining_rejected_storage_error = 0;
        runtime.external_mining_stale_work_detected = 0;

        let state = TestState {
            chain: Arc::new(RwLock::new(chain)),
            storage,
            runtime: Arc::new(RwLock::new(runtime)),
            p2p: None,
        };

        let Json(resp) = get_runtime_status(State(state)).await;
        let data = resp.data.expect("runtime status data");
        assert_eq!(data.external_mining_submit_total, 5);
        assert_eq!(data.external_mining_submit_outcome_total, 7);
        assert!(!data.external_mining_submit_outcome_counters_coherent);
        assert_eq!(data.external_mining_submit_outcome_counter_delta, -2);
        assert_eq!(data.external_mining_rejection_reason_total, 1);
        assert!(data.external_mining_rejection_counters_coherent);
        assert_eq!(data.external_mining_surface_health, "counter_mismatch");
        assert_eq!(data.external_mining_template_health, "counter_mismatch");
    }

    #[tokio::test]
    async fn runtime_status_external_mining_efficiency_rollups_stay_bounded_and_coherent() {
        let path = temp_db_path("runtime-mining-efficiency-bounds");
        let storage = Arc::new(Storage::open(path.to_str().unwrap()).expect("storage"));
        let chain = storage
            .load_or_init_genesis("testnet-dev".to_string())
            .expect("genesis");

        let mut runtime = NodeRuntimeStats::default();
        runtime.external_mining_stale_work_detected = 2;
        runtime.external_mining_rejected_stale_template = 5;
        runtime.external_mining_submit_accepted = 0;
        runtime.external_mining_submit_rejected = 5;
        runtime.accepted_mined_blocks = 0;
        runtime.rejected_mined_blocks = 5;
        runtime.external_mining_templates_emitted = 0;

        let state = TestState {
            chain: Arc::new(RwLock::new(chain)),
            storage,
            runtime: Arc::new(RwLock::new(runtime)),
            p2p: None,
        };

        let Json(resp) = get_runtime_status(State(state)).await;
        let data = resp.data.expect("runtime status payload");
        assert_eq!(data.external_mining_worker_efficiency_bps, 0);
        assert_eq!(data.external_mining_stale_efficiency_bps, 0);
        assert_eq!(data.external_mining_template_usefulness_bps, 0);
        assert!(data.external_mining_stale_efficiency_bps <= 10_000);
        assert!(data.external_mining_template_usefulness_bps <= 10_000);
        assert!(data
            .external_mining_template_rollup
            .contains("stale_efficiency_bps=0"));
    }

    #[tokio::test]
    async fn runtime_status_normalizes_contradictory_sync_and_node_signals() {
        let path = temp_db_path("runtime-sync-node-normalization");
        let storage = Arc::new(Storage::open(path.to_str().unwrap()).expect("storage"));
        let chain = storage
            .load_or_init_genesis("testnet-dev".to_string())
            .expect("genesis");
        let mut runtime = NodeRuntimeStats::default();
        runtime.sync_pipeline.phase = SyncPhase::ValidationApplication;
        runtime.sync_pipeline.counters.blocks_requested = 3;
        runtime.sync_pipeline.counters.blocks_acquired = 1;
        runtime.sync_pipeline.counters.blocks_validated = 4;
        runtime.sync_pipeline.counters.blocks_applied = 4;
        runtime.sync_pipeline.last_error = Some("validation mismatch".to_string());
        runtime.active_alerts = vec!["sync stalled".to_string()];
        runtime.last_self_audit_ok = false;
        runtime.last_self_audit_issue_count = 1;

        let state = TestState {
            chain: Arc::new(RwLock::new(chain)),
            storage,
            runtime: Arc::new(RwLock::new(runtime)),
            p2p: None,
        };

        let Json(resp) = get_runtime_status(State(state)).await;
        let data = resp.data.expect("runtime status data");
        assert!(!data.sync_counters_coherent);
        assert_eq!(data.sync_surface_health, "degraded");
        assert_eq!(data.sync_blocks_request_backlog, 2);
        assert_eq!(data.sync_blocks_validation_backlog, 0);
        assert_eq!(data.node_runtime_surface_health, "degraded");
        assert_eq!(data.recovery_confidence, "low");
        assert!(data.recovery_confidence_non_misleading);
    }

    #[tokio::test]
    async fn runtime_status_surfaces_recovery_confidence_coherently() {
        let path = temp_db_path("runtime-recovery-confidence");
        let storage = Arc::new(Storage::open(path.to_str().unwrap()).expect("storage"));
        let chain = storage
            .load_or_init_genesis("testnet-dev".to_string())
            .expect("genesis");
        let mut runtime = NodeRuntimeStats::default();
        runtime.last_self_audit_ok = true;
        runtime.startup_fastboot_used = true;
        runtime.startup_snapshot_detected = true;
        runtime.startup_snapshot_validated = true;

        let state = TestState {
            chain: Arc::new(RwLock::new(chain)),
            storage,
            runtime: Arc::new(RwLock::new(runtime)),
            p2p: None,
        };

        let Json(resp) = get_runtime_status(State(state)).await;
        let data = resp.data.expect("runtime status data");
        assert_eq!(data.recovery_confidence, "high");
        assert!(data
            .recovery_confidence_reason
            .contains("snapshot validation"));
        assert!(data.recovery_confidence_non_misleading);
    }

    #[tokio::test]
    async fn runtime_status_alert_classes_remain_coherent_under_mixed_degraded_states() {
        let path = temp_db_path("runtime-alert-classes-mixed-degraded");
        let storage = Arc::new(Storage::open(path.to_str().unwrap()).expect("storage"));
        let chain = storage
            .load_or_init_genesis("testnet-dev".to_string())
            .expect("genesis");
        let mut runtime = NodeRuntimeStats::default();
        runtime.last_self_audit_ok = false;
        runtime.last_self_audit_issue_count = 2;
        runtime.sync_pipeline.last_error = Some("peer timeout".to_string());
        runtime.tx_rebroadcast_attempts = 1;
        runtime.tx_rebroadcast_success = 0;
        runtime.external_mining_submit_accepted = 1;
        runtime.external_mining_submit_rejected = 1;
        runtime.external_mining_rejected_stale_template = 1;
        runtime.active_alerts = vec![
            "high mempool size: 999".to_string(),
            "height stagnant for 900 seconds".to_string(),
        ];

        let state = TestState {
            chain: Arc::new(RwLock::new(chain)),
            storage,
            runtime: Arc::new(RwLock::new(runtime)),
            p2p: None,
        };

        let Json(resp) = get_runtime_status(State(state)).await;
        let data = resp.data.expect("runtime status data");
        assert_eq!(data.node_runtime_surface_health, "degraded");
        assert!(data
            .runtime_alert_classes
            .contains(&"node_integrity".to_string()));
        assert!(data
            .runtime_alert_classes
            .contains(&"sync_pipeline".to_string()));
        assert!(data
            .runtime_alert_classes
            .contains(&"mempool_pressure".to_string()));
        assert!(data
            .runtime_alert_classes
            .contains(&"mining_submissions".to_string()));
        assert!(data
            .runtime_alert_classes
            .contains(&"tip_stagnation".to_string()));
        assert_ne!(data.incident_primary_surface, "none");
        assert!(data.incident_summary.contains("runtime_health_slo_bps="));
        assert!(data.no_go_escalation);
        assert!(!data.no_go_reasons.is_empty());
        assert!(data.remediation_summary.contains("remediation:"));
    }

    #[tokio::test]
    async fn runtime_status_slo_style_rollups_align_with_counter_health() {
        let path = temp_db_path("runtime-slo-rollup-alignment");
        let storage = Arc::new(Storage::open(path.to_str().unwrap()).expect("storage"));
        let chain = storage
            .load_or_init_genesis("testnet-dev".to_string())
            .expect("genesis");
        let mut runtime = NodeRuntimeStats::default();
        runtime.last_self_audit_ok = true;
        runtime.sync_pipeline.phase = SyncPhase::HeaderDiscovery;
        runtime.sync_pipeline.counters.blocks_requested = 2;
        runtime.sync_pipeline.counters.blocks_acquired = 2;
        runtime.sync_pipeline.counters.blocks_validated = 2;
        runtime.sync_pipeline.counters.blocks_applied = 2;
        runtime.tx_inbound_total = 4;
        runtime.tx_inbound_accepted_total = 3;
        runtime.tx_inbound_dropped_total = 1;
        runtime.dropped_p2p_txs = 1;
        runtime.dropped_p2p_txs_duplicate_mempool = 1;
        runtime.tx_rebroadcast_attempts = 1;
        runtime.tx_rebroadcast_success = 1;
        runtime.external_mining_submit_accepted = 2;
        runtime.external_mining_submit_rejected = 0;
        runtime.accepted_mined_blocks = 2;
        runtime.rejected_mined_blocks = 0;

        let state = TestState {
            chain: Arc::new(RwLock::new(chain)),
            storage,
            runtime: Arc::new(RwLock::new(runtime)),
            p2p: None,
        };

        let Json(resp) = get_runtime_status(State(state)).await;
        let data = resp.data.expect("runtime status data");
        assert_eq!(data.tx_inbound_counter_delta, 0);
        assert!(data.tx_inbound_counters_coherent);
        assert_eq!(data.sync_surface_health, "active");
        assert_eq!(data.external_mining_surface_health, "healthy");
        assert_eq!(data.sync_health_slo_bps, 10_000);
        assert_eq!(data.mining_health_slo_bps, 10_000);
        assert!(data.runtime_health_slo_bps >= 9_000);
        assert!(!data.no_go_escalation);
        assert!(data.no_go_reasons.is_empty());
    }

    #[tokio::test]
    async fn runtime_status_keeps_existing_runtime_fields_stable() {
        let path = temp_db_path("runtime-existing-fields-stable");
        let storage = Arc::new(Storage::open(path.to_str().unwrap()).expect("storage"));
        let chain = storage
            .load_or_init_genesis("testnet-dev".to_string())
            .expect("genesis");
        let mut runtime = NodeRuntimeStats::default();
        runtime.accepted_p2p_blocks = 9;
        runtime.rejected_p2p_blocks = 2;
        runtime.duplicate_p2p_blocks = 1;
        runtime.accepted_mined_blocks = 4;
        runtime.rejected_mined_blocks = 1;

        let state = TestState {
            chain: Arc::new(RwLock::new(chain)),
            storage,
            runtime: Arc::new(RwLock::new(runtime)),
            p2p: None,
        };

        let Json(resp) = get_runtime_status(State(state)).await;
        let data = resp.data.expect("runtime status data");
        assert_eq!(data.accepted_p2p_blocks, 9);
        assert_eq!(data.rejected_p2p_blocks, 2);
        assert_eq!(data.duplicate_p2p_blocks, 1);
        assert_eq!(data.accepted_mined_blocks, 4);
        assert_eq!(data.rejected_mined_blocks, 1);
    }

    #[tokio::test]
    async fn runtime_events_summary_includes_runtime_rollup_without_regressing_counts() {
        let path = temp_db_path("runtime-event-summary-rollup");
        let storage = Arc::new(Storage::open(path.to_str().unwrap()).expect("storage"));
        storage
            .append_runtime_event("info", "sync_phase_change", "headers discovered")
            .expect("append event");
        storage
            .append_runtime_event("warn", "mining_reject", "invalid_pow")
            .expect("append event");
        let chain = storage
            .load_or_init_genesis("testnet-dev".to_string())
            .expect("genesis");
        let mut runtime = NodeRuntimeStats::default();
        runtime.last_self_audit_ok = true;
        runtime.sync_pipeline.last_error = Some("peer timeout".to_string());
        runtime.tx_rebroadcast_attempts = 1;
        runtime.tx_rebroadcast_success = 0;
        runtime.external_mining_submit_accepted = 1;
        runtime.external_mining_submit_rejected = 1;
        runtime.external_mining_rejected_invalid_pow = 1;

        let state = TestState {
            chain: Arc::new(RwLock::new(chain)),
            storage,
            runtime: Arc::new(RwLock::new(runtime)),
            p2p: None,
        };

        let Json(resp) =
            get_runtime_events_summary(State(state), Query(RuntimeEventsQuery { limit: Some(50) }))
                .await;
        let data = resp.data.expect("runtime events summary");
        assert_eq!(data.scanned_event_count, 2);
        assert_eq!(data.by_kind.get("sync_phase_change").copied(), Some(1));
        assert_eq!(data.by_level.get("warn").copied(), Some(1));
        assert_eq!(data.runtime_surface_rollup.sync_surface_health, "degraded");
        assert_eq!(
            data.runtime_surface_rollup.tx_propagation_health,
            "counter_mismatch"
        );
        assert_eq!(
            data.runtime_surface_rollup.external_mining_surface_health,
            "counter_mismatch"
        );
        assert_eq!(
            data.runtime_surface_rollup.external_mining_template_health,
            "counter_mismatch"
        );
        assert_eq!(
            data.incident_snapshot.primary_surface,
            data.runtime_surface_rollup.incident_primary_surface
        );
        assert_eq!(data.trend_windows.len(), 3);
        assert!(data
            .trend_windows
            .iter()
            .all(|window| window.event_count <= data.scanned_event_count));
    }

    #[tokio::test]
    async fn runtime_events_trend_windows_and_incident_snapshots_stay_coherent_and_bounded() {
        let path = temp_db_path("runtime-event-summary-trend-windows");
        let storage = Arc::new(Storage::open(path.to_str().unwrap()).expect("storage"));
        storage
            .append_runtime_event("warn", "sync_phase_change", "sync slowed")
            .expect("append event");
        storage
            .append_runtime_event("error", "mempool_pressure", "mempool saturated")
            .expect("append event");
        storage
            .append_runtime_event("info", "snapshot", "snapshot captured")
            .expect("append event");
        let chain = storage
            .load_or_init_genesis("testnet-dev".to_string())
            .expect("genesis");
        let mut runtime = NodeRuntimeStats::default();
        runtime.last_self_audit_ok = true;
        runtime.sync_pipeline.last_error = Some("peer timeout".to_string());
        runtime.active_alerts = vec!["sync stalled".to_string()];

        let state = TestState {
            chain: Arc::new(RwLock::new(chain)),
            storage,
            runtime: Arc::new(RwLock::new(runtime)),
            p2p: None,
        };

        let Json(resp) =
            get_runtime_events_summary(State(state), Query(RuntimeEventsQuery { limit: Some(50) }))
                .await;
        let data = resp.data.expect("runtime events summary");
        assert_eq!(data.scanned_event_count, 3);
        assert_eq!(data.trend_windows.len(), 3);
        assert!(data
            .trend_windows
            .windows(2)
            .all(|pair| pair[0].event_count <= pair[1].event_count));
        assert!(data
            .trend_windows
            .iter()
            .all(|window| window.event_count <= 3));
        assert!(data
            .trend_windows
            .iter()
            .all(|window| window.warn_or_error_count <= window.event_count));
        assert!(data
            .trend_windows
            .iter()
            .all(|window| window.incident_snapshot.summary.len() < 220));
        assert!(data
            .trend_windows
            .iter()
            .all(|window| window.incident_snapshot.indicators.len() <= 5));
        assert_eq!(
            data.incident_snapshot.primary_surface,
            data.runtime_surface_rollup.incident_primary_surface
        );
        assert_eq!(
            data.incident_snapshot.runtime_health_slo_bps,
            data.runtime_surface_rollup.runtime_health_slo_bps
        );
        assert_eq!(
            data.incident_snapshot.no_go_escalation,
            data.runtime_surface_rollup.no_go_escalation
        );
        assert_eq!(
            data.incident_snapshot.no_go_reasons,
            data.runtime_surface_rollup.no_go_reasons
        );
    }

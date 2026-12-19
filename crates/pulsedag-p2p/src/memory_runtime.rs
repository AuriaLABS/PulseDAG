use super::*;

#[derive(Clone)]
pub struct MemoryP2pHandle {
    inner: Arc<Mutex<InnerState>>,
}

impl MemoryP2pHandle {
    pub fn new(chain_id: String, peers: Vec<String>) -> (Self, InboundReceiver) {
        let (_inbound_tx, inbound_rx) = inbound_channel();
        let mut state = InnerState::default();
        state.chain_id = chain_id.clone();
        state.mode = P2P_MODE_MEMORY_SIMULATED.into();
        state.runtime_mode_detail = "in-process-dispatch".into();
        state.peer_id = "memory".into();
        state.listening = vec!["memory://local".into()];
        state.connected_peers = peers;
        state.topics = topic_names(&chain_id);
        state.subscriptions_active = state.topics.len();
        state.runtime_started = true;
        (
            Self {
                inner: Arc::new(Mutex::new(state)),
            },
            inbound_rx,
        )
    }
}

impl P2pHandle for MemoryP2pHandle {
    fn send_protocol_sync_v1(
        &self,
        peer_id: &str,
        wire: &ProtocolSyncWireV1,
    ) -> Result<(), PulseError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        validate_protocol_sync_send(&inner, peer_id, wire)?;
        inner.publish_attempts = inner.publish_attempts.saturating_add(1);
        inner.broadcasted_messages = inner.broadcasted_messages.saturating_add(1);
        inner.last_message_kind = Some(format!("protocol-sync:{}", wire.kind()));
        Ok(())
    }

    fn configure_fast_sync_capabilities_v1(
        &self,
        capabilities: FastSyncCapabilitiesV1,
    ) -> Result<(), PulseError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        inner
            .protocol_capability_transport
            .configure_fast_sync_capabilities(capabilities)
            .map_err(|error| {
                PulseError::Internal(format!("invalid fast-sync p2p capabilities: {error:?}"))
            })
    }

    fn fast_sync_eligible_peers_v1(&self) -> Result<Vec<String>, PulseError> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        let mut peers = inner.protocol_capability_transport.eligible_v2_peers();
        peers.retain(|peer| {
            inner
                .protocol_capability_transport
                .fast_sync_peer_authorized(peer)
        });
        Ok(peers)
    }

    fn send_fast_sync_v1(&self, peer_id: &str, wire: &FastSyncWireV1) -> Result<(), PulseError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        validate_fast_sync_send(&inner, peer_id, wire)?;
        inner.publish_attempts = inner.publish_attempts.saturating_add(1);
        inner.broadcasted_messages = inner.broadcasted_messages.saturating_add(1);
        inner.last_message_kind = Some(format!("fast-sync:{}", wire.kind()));
        Ok(())
    }

    fn configure_compact_relay_capabilities_v1(
        &self,
        capabilities: CompactRelayCapabilitiesV1,
    ) -> Result<(), PulseError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        let chain_id = inner.chain_id.clone();
        inner
            .compact_relay_runtime
            .configure_local(&chain_id, capabilities)
            .map_err(|error| {
                PulseError::Internal(format!("invalid compact-relay p2p capabilities: {error:?}"))
            })
    }

    fn compact_relay_eligible_peers_v1(&self) -> Result<Vec<String>, PulseError> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        let mut peers = inner.protocol_capability_transport.eligible_v2_peers();
        peers.retain(|peer| inner.compact_relay_runtime.peer_session_authorized(peer));
        Ok(peers)
    }

    fn send_compact_relay_v1(
        &self,
        peer_id: &str,
        wire: &CompactRelayWireV1,
    ) -> Result<(), PulseError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        validate_compact_relay_send(&inner, peer_id, wire)?;
        inner.publish_attempts = inner.publish_attempts.saturating_add(1);
        inner.broadcasted_messages = inner.broadcasted_messages.saturating_add(1);
        inner.last_message_kind = Some(format!("compact-relay:{}", wire.kind()));
        Ok(())
    }

    fn configure_protocol_capabilities_v1(
        &self,
        capabilities: ProtocolCapabilitiesV1,
    ) -> Result<(), PulseError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        let chain_id = inner.chain_id.clone();
        inner
            .protocol_capability_transport
            .configure_local_capabilities(&chain_id, capabilities)
            .map_err(|error| {
                PulseError::Internal(format!("invalid protocol-v2 p2p capabilities: {error:?}"))
            })?;
        inner.compact_relay_runtime.reset_local();
        Ok(())
    }

    fn local_protocol_capabilities_v1(&self) -> Result<Option<ProtocolCapabilitiesV1>, PulseError> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        Ok(inner
            .protocol_capability_transport
            .local_capabilities()
            .cloned())
    }

    fn protocol_sync_eligible_peers_v1(&self) -> Result<Vec<String>, PulseError> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        Ok(inner.protocol_capability_transport.eligible_v2_peers())
    }

    fn update_tip_inventory(&self, inventory: TipInventoryStatus) -> Result<(), PulseError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        next_local_tip_inventory(&mut inner, inventory);
        Ok(())
    }

    fn broadcast_transaction(&self, tx: &Transaction) -> Result<(), PulseError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        let tx_id = message_id_for_tx(tx);
        if !should_relay_outbound_tx(&mut inner, &tx_id, now_unix()) {
            note_drop_reason(&mut inner, "duplicate_tx_outbound".into());
            return Ok(());
        }
        if !admit_tx_relay_under_budget(&mut inner, &tx_id, tx.fee, now_unix()) {
            note_drop_reason(&mut inner, "tx_budget_suppressed".into());
            return Ok(());
        }
        record_outbound_tx_relay(&mut inner, &tx_id, now_unix());
        inner.known_txids.insert(tx.txid.clone());
        inner.seen_message_ids.insert(tx_id);
        inner.publish_attempts += 1;
        inner.broadcasted_messages += 1;
        inner.last_message_kind = Some("tx".into());
        *inner
            .per_topic_publishes
            .entry("memory-txs".into())
            .or_insert(0) += 1;
        Ok(())
    }

    fn broadcast_block(&self, block: &Block) -> Result<(), PulseError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        let block_id = message_id_for_block(block);
        if !should_relay_outbound_block(&mut inner, &block_id, now_unix()) {
            note_drop_reason(&mut inner, "duplicate_block_outbound".into());
            return Ok(());
        }
        inner.known_block_hashes.insert(block.hash.clone());
        inner.seen_message_ids.insert(block_id);
        inner.publish_attempts += 1;
        inner.broadcasted_messages += 1;
        inner.last_message_kind = Some("block".into());
        *inner
            .per_topic_publishes
            .entry("memory-blocks".into())
            .or_insert(0) += 1;
        Ok(())
    }

    fn request_tips(&self) -> Result<(), PulseError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        inner.publish_attempts += 1;
        inner.broadcasted_messages += 1;
        inner.last_message_kind = Some("get-tips".into());
        Ok(())
    }

    fn send_tips(&self, _tips: &[PulseHash]) -> Result<(), PulseError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        inner.publish_attempts += 1;
        inner.broadcasted_messages += 1;
        inner.last_message_kind = Some("tips".into());
        Ok(())
    }

    fn request_block_headers(&self, hashes: &[PulseHash]) -> Result<(), PulseError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        inner.publish_attempts += 1;
        inner.broadcasted_messages += 1;
        inner.block_headers_requested = inner
            .block_headers_requested
            .saturating_add(hashes.len() as u64);
        inner.last_message_kind = Some("get-block-headers".into());
        Ok(())
    }

    fn send_block_headers(&self, headers: &[BlockHeaderAnnouncement]) -> Result<(), PulseError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        inner.publish_attempts += 1;
        inner.broadcasted_messages += 1;
        inner.block_header_batches_received = inner.block_header_batches_received.saturating_add(1);
        inner.block_headers_received = inner
            .block_headers_received
            .saturating_add(headers.len() as u64);
        inner.last_message_kind = Some("block-headers".into());
        Ok(())
    }

    fn request_block_broadcast(&self, _hash: &PulseHash) -> Result<(), PulseError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        inner.publish_attempts += 1;
        inner.broadcasted_messages += 1;
        inner.blocks_requested = inner.blocks_requested.saturating_add(1);
        inner.getblock_requests_sent_total = inner.getblock_requests_sent_total.saturating_add(1);
        inner.last_message_kind = Some("get-block".into());
        Ok(())
    }

    fn request_block_from(
        &self,
        peer_id: &str,
        hash: &PulseHash,
    ) -> Result<PeerAddressedBlockRequest, PulseError> {
        let sent_at = now_unix();
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        if !inner.connected_peers.iter().any(|p| p == peer_id)
            && inner.active_connections.get(peer_id).copied().unwrap_or(0) == 0
        {
            inner.peer_addressed_getblock_transport_error_total = inner
                .peer_addressed_getblock_transport_error_total
                .saturating_add(1);
            return Err(PulseError::Internal(format!(
                "peer {peer_id} is not a direct request-capable session"
            )));
        }
        let request_id =
            reserve_peer_addressed_getblock_local_request_id(&mut inner, peer_id, hash, sent_at)?;
        inner.publish_attempts += 1;
        inner.broadcasted_messages += 1;
        inner.blocks_requested = inner.blocks_requested.saturating_add(1);
        inner.getblock_requests_sent_total = inner.getblock_requests_sent_total.saturating_add(1);
        inner.peer_addressed_getblock_sent_total =
            inner.peer_addressed_getblock_sent_total.saturating_add(1);
        inner.outstanding_getblock_requests.insert(
            request_id.clone(),
            OutstandingGetBlockRequest {
                request_id: request_id.clone(),
                target_peer_id: peer_id.to_string(),
                block_hash: hash.clone(),
                completed: false,
            },
        );
        inner.last_message_kind = Some("get-block-from".into());
        Ok(PeerAddressedBlockRequest {
            request_id,
            requested_peer_id: peer_id.to_string(),
            block_hash: hash.clone(),
            sent_at,
        })
    }

    fn announce_block_inventory(&self, hashes: &[PulseHash]) -> Result<(), PulseError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        for hash in hashes {
            inner.known_block_hashes.insert(hash.clone());
        }
        inner.publish_attempts += 1;
        inner.broadcasted_messages += 1;
        inner.headers_announced = inner.headers_announced.saturating_add(hashes.len() as u64);
        inner.last_message_kind = Some("inv-block".into());
        Ok(())
    }

    fn request_headers(
        &self,
        _locator: &[PulseHash],
        _stop_hash: Option<&PulseHash>,
        _limit: usize,
    ) -> Result<(), PulseError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        inner.publish_attempts += 1;
        inner.broadcasted_messages += 1;
        inner.header_requests_sent = inner.header_requests_sent.saturating_add(1);
        inner.last_message_kind = Some("get-headers".into());
        Ok(())
    }

    fn request_headers_from(
        &self,
        peer_id: &str,
        _request_id: &str,
        _locator: &[PulseHash],
        _stop_hash: Option<&PulseHash>,
        _limit: usize,
    ) -> Result<(), PulseError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        if !inner.connected_peers.iter().any(|peer| peer == peer_id) {
            return Err(PulseError::Internal(format!(
                "peer {peer_id} is not connected for peer-addressed GetHeaders"
            )));
        }
        inner.publish_attempts += 1;
        inner.broadcasted_messages += 1;
        inner.header_requests_sent = inner.header_requests_sent.saturating_add(1);
        inner.last_message_kind = Some("get-headers-from".into());
        Ok(())
    }

    fn send_headers(&self, headers: &[HeaderInventory]) -> Result<(), PulseError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        inner.publish_attempts += 1;
        inner.broadcasted_messages += 1;
        inner.headers_sent = inner.headers_sent.saturating_add(headers.len() as u64);
        inner.last_message_kind = Some("headers".into());
        Ok(())
    }

    fn send_headers_to(
        &self,
        peer_id: &str,
        _request_id: &str,
        headers: &[HeaderInventory],
    ) -> Result<(), PulseError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        if !inner.connected_peers.iter().any(|peer| peer == peer_id) {
            return Err(PulseError::Internal(format!(
                "peer {peer_id} is not connected for peer-addressed Headers"
            )));
        }
        inner.publish_attempts += 1;
        inner.broadcasted_messages += 1;
        inner.headers_sent = inner.headers_sent.saturating_add(headers.len() as u64);
        inner.last_message_kind = Some("headers-to".into());
        Ok(())
    }

    fn send_block_data(
        &self,
        _request_hash: Option<&PulseHash>,
        _block: Option<&Block>,
    ) -> Result<(), PulseError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        inner.publish_attempts += 1;
        inner.broadcasted_messages += 1;
        inner.last_message_kind = Some("block-data".into());
        Ok(())
    }

    fn status(&self) -> Result<P2pStatus, PulseError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        refresh_connected_peers_from_health(&mut inner);
        enforce_connectivity_aware_cooldown_floor(&mut inner, now_unix());
        let (
            peers_under_cooldown,
            peers_under_flap_guard,
            peer_lifecycle_healthy,
            peer_lifecycle_watch,
            peer_lifecycle_degraded,
            peer_lifecycle_cooldown,
            peer_lifecycle_recovering,
            peer_retention_active_total,
            peer_retention_recovering_total,
            peer_retention_cooldown_total,
            peer_sync_eligible_total,
            peer_sync_suppressed_total,
            degraded_mode,
            peer_recovery,
        ) = peer_recovery_snapshot(&inner);
        let sync_candidates = sync_candidates_snapshot(&inner);
        let selected_sync_peer =
            update_selected_sync_peer(&mut inner, &sync_candidates, now_unix());
        let connected_slots_in_use = inner.connected_peers.len();
        let available_connection_slots = inner
            .connection_slot_budget
            .saturating_sub(connected_slots_in_use);
        let (
            topology_bucket_count,
            topology_distinct_buckets,
            topology_dominant_bucket_share_bps,
            topology_diversity_score_bps,
        ) = topology_stats_for_connected_peers(&inner.connected_peers);
        let (inbound_peer_final_state, outbound_peer_final_state) =
            peer_final_state_snapshots(&inner);
        let (
            asymmetric_connectivity_diagnostics,
            inbound_connections_not_counted,
            bootnode_peer_accounting_mismatch,
            bootnode_inbound_peers_counted,
        ) = connectivity_accounting_diagnostics(&mut inner);
        Ok(P2pStatus {
            inbound_queue: inner
                .inbound_queue_account
                .as_ref()
                .map(|account| account.status())
                .unwrap_or_default(),
            inbound_oversized_rejected_total: inner.inbound_oversized_rejected_total,
            chain_id: inner.chain_id.clone(),
            mode: inner.mode.clone(),
            peer_id: inner.peer_id.clone(),
            listening: inner.listening.clone(),
            connected_peers: inner.connected_peers.clone(),
            topics: inner.topics.clone(),
            mdns: inner.mdns,
            kademlia: inner.kademlia,
            broadcasted_messages: inner.broadcasted_messages,
            publish_attempts: inner.publish_attempts,
            seen_message_ids: inner.seen_message_ids.len(),
            queued_messages: inner.queued_messages,
            queued_block_messages: inner.queued_block_messages,
            queued_non_block_messages: inner.queued_non_block_messages,
            queue_max_depth: inner.queue_max_depth,
            dequeued_block_messages: inner.dequeued_block_messages,
            dequeued_non_block_messages: inner.dequeued_non_block_messages,
            queue_block_priority_picks: inner.queue_block_priority_picks,
            queue_priority_tx_lane_picks: inner.queue_priority_tx_lane_picks,
            queue_standard_tx_lane_picks: inner.queue_standard_tx_lane_picks,
            queue_non_block_fair_picks: inner.queue_non_block_fair_picks,
            queue_starvation_relief_picks: inner.queue_starvation_relief_picks,
            queue_backpressure_drops: inner.queue_backpressure_drops,
            inbound_messages: inner.inbound_messages,
            compact_relay_transport: inner.compact_relay_transport.clone(),
            runtime_started: inner.runtime_started,
            runtime_mode_detail: inner.runtime_mode_detail.clone(),
            swarm_events_seen: inner.swarm_events_seen,
            subscriptions_active: inner.subscriptions_active,
            remote_sync_subscribed_peer_ids: remote_sync_subscribed_peers_snapshot(&inner),
            remote_sync_subscription_events_total: inner.remote_sync_subscription_events_total,
            remote_sync_unsubscription_events_total: inner.remote_sync_unsubscription_events_total,
            last_message_kind: inner.last_message_kind.clone(),
            last_swarm_event: inner.last_swarm_event.clone(),
            per_topic_publishes: inner.per_topic_publishes.clone(),
            inbound_decode_failed: inner.inbound_decode_failed,
            inbound_chain_mismatch_dropped: inner.inbound_chain_mismatch_dropped,
            inbound_duplicates_suppressed: inner.inbound_duplicates_suppressed,
            outbound_duplicates_suppressed: inner.outbound_duplicates_suppressed,
            inv_blocks_received: inner.inv_blocks_received,
            inv_hashes_known: inner.inv_hashes_known,
            inv_hashes_requested: inner.inv_hashes_requested,
            header_requests_received: inner.header_requests_received,
            header_requests_sent: inner.header_requests_sent,
            headers_received: inner.headers_received,
            headers_sent: inner.headers_sent,
            headers_announced: inner.headers_announced,
            dependency_fetches_scheduled: inner.dependency_fetches_scheduled,
            parent_first_fetches: inner.parent_first_fetches,
            relay_loop_prevented: inner.relay_loop_prevented,
            seen_cache_ttl_secs: MESSAGE_DEDUP_WINDOW_SECS,
            recovery_rebroadcast_ttl_secs: RECOVERY_REBROADCAST_GRACE_SECS,
            max_inventory_length: MAX_INV_BLOCK_HASHES,
            max_request_fanout: MAX_INV_BLOCK_REQUEST_FANOUT,
            tx_inbound_received: inner.tx_inbound_received,
            tx_inbound_accepted: inner.tx_inbound_accepted,
            tx_inbound_duplicate: inner.tx_inbound_duplicate,
            tx_inbound_invalid: inner.tx_inbound_invalid,
            tx_relayed: inner
                .tx_outbound_first_seen_relayed
                .saturating_add(inner.tx_outbound_recovery_relayed),
            tx_relay_suppressed_budget: inner.tx_outbound_budget_suppressed,
            tx_relay_suppressed_duplicate: inner.tx_outbound_duplicates_suppressed,
            tx_outbound_duplicates_suppressed: inner.tx_outbound_duplicates_suppressed,
            tx_outbound_first_seen_relayed: inner.tx_outbound_first_seen_relayed,
            tx_outbound_recovery_relayed: inner.tx_outbound_recovery_relayed,
            tx_outbound_priority_relayed: inner.tx_outbound_priority_relayed,
            tx_outbound_budget_suppressed: inner.tx_outbound_budget_suppressed,
            tx_outbound_recovery_budget_suppressed: inner.tx_outbound_recovery_budget_suppressed,
            block_outbound_duplicates_suppressed: inner.block_outbound_duplicates_suppressed,
            block_outbound_first_seen_relayed: inner.block_outbound_first_seen_relayed,
            block_outbound_recovery_relayed: inner.block_outbound_recovery_relayed,
            last_drop_reason: inner.last_drop_reason.clone(),
            peer_reconnect_attempts: inner.peer_reconnect_attempts,
            peer_recovery_success_count: inner.peer_recovery_success_count,
            last_peer_recovery_unix: inner.last_peer_recovery_unix,
            peer_cooldown_suppressed_count: inner.peer_cooldown_suppressed_count,
            peer_flap_suppressed_count: inner.peer_flap_suppressed_count,
            peer_message_rate_limited_count: inner.peer_message_rate_limited_count,
            peer_effective_count: inner.connected_peers.len().max(peer_sync_eligible_total),
            peer_min_target_missed_total: inner.peer_min_target_missed_total,
            peer_min_target_reconnect_attempt_total: inner.peer_min_target_reconnect_attempt_total,
            peer_min_target_reconnect_success_total: inner.peer_min_target_reconnect_success_total,
            peer_below_target_duration_seconds: inner
                .peer_below_target_since_unix
                .map(|since| now_unix().saturating_sub(since))
                .unwrap_or(0),
            peer_below_target_blocked_reason: inner.peer_below_target_blocked_reason.clone(),
            peer_recovery_state: peer_recovery_state(&inner),
            peer_cooldown_bypassed_for_connectivity_total: inner
                .peer_cooldown_bypassed_for_connectivity_total,
            peer_rate_limit_recovery_suppressed_total: inner
                .peer_rate_limit_recovery_suppressed_total,
            peer_rate_limit_by_kind_total: inner.peer_rate_limit_by_kind_total.clone(),
            message_rate_limited_total: inner.message_rate_limited_total.clone(),
            recovery_queue_depth: inner.recovery_queue_depth,
            recovery_queue_dropped_total: inner.recovery_queue_dropped_total,
            recovery_queue_delayed_total: inner.recovery_queue_delayed_total,
            requested_blockdata_rate_limited_total: inner.requested_blockdata_rate_limited_total,
            unsolicited_blockdata_rate_limited_total: inner
                .unsolicited_blockdata_rate_limited_total,
            peer_health_penalty_total: inner.peer_health_penalty_total.clone(),
            peer_suppressed_dial_count: inner.peer_suppressed_dial_count,
            peers_under_cooldown,
            peers_under_flap_guard,
            peer_lifecycle_healthy,
            peer_lifecycle_watch,
            peer_lifecycle_degraded,
            peer_lifecycle_cooldown,
            peer_lifecycle_recovering,
            peer_retention_active_total,
            peer_retention_recovering_total,
            peer_retention_cooldown_total,
            peer_sync_eligible_total,
            peer_sync_suppressed_total,
            degraded_mode,
            connection_shaping_active: mode_connected_peers_are_real_network(&inner.mode),
            peer_recovery,
            sync_candidates,
            selected_sync_peer,
            connection_slot_budget: inner.connection_slot_budget,
            connected_slots_in_use,
            available_connection_slots,
            sync_selection_sticky_until_unix: (inner.sync_selection_sticky_until_unix > 0)
                .then_some(inner.sync_selection_sticky_until_unix),
            topology_bucket_count,
            topology_distinct_buckets,
            topology_dominant_bucket_share_bps,
            topology_diversity_score_bps,
            blocks_requested: inner.blocks_requested,
            blocks_received: inner.blocks_received,
            invalid_blocks_received: inner.invalid_blocks_received,
            orphan_blocks_received: inner.orphan_blocks_received,
            duplicate_blocks_received: inner.duplicate_blocks_received,
            peer_penalties: inner.peer_penalties,
            active_connections_by_peer: inner.active_connections.clone(),
            active_connection_total: inner.active_connections.values().copied().sum(),
            last_connection_established_peer: inner.last_connection_established_peer.clone(),
            last_connection_closed_peer: inner.last_connection_closed_peer.clone(),
            last_connection_closed_remaining_count: inner.last_connection_closed_remaining_count,
            last_outgoing_connection_error_peer: inner.last_outgoing_connection_error_peer.clone(),
            last_incoming_connection_error_peer: inner.last_incoming_connection_error_peer.clone(),
            last_dial_error: inner.last_dial_error.clone(),
            last_disconnect_reason: inner.last_disconnect_reason.clone(),
            last_peer_state_transition: inner.last_peer_state_transition.clone(),
            bootstrap_dial_attempts: inner.bootstrap_dial_attempts,
            bootstrap_dial_successes: inner.bootstrap_dial_successes,
            bootstrap_dial_failures: inner.bootstrap_dial_failures,
            bootstrap_connected_peer_ids: inner.bootstrap_connected_peer_ids.clone(),
            bootnodes_configured: inner.bootnodes_configured.clone(),
            bootnodes_connected: inner
                .bootnodes_configured
                .iter()
                .filter_map(|addr| parse_bootnode_multiaddr(addr).map(|(peer, _)| peer.to_string()))
                .filter(|peer| inner.active_connections.get(peer).copied().unwrap_or(0) > 0)
                .collect(),
            pending_bootnode_dials: inner.pending_bootnode_dials.iter().cloned().collect(),
            bootnode_redial_attempts: inner.bootnode_redial_attempts,
            bootnode_redial_successes: inner.bootnode_redial_successes,
            bootnode_redial_failures: inner.bootnode_redial_failures,
            bootnode_reconnect_scheduled_total: inner.bootnode_reconnect_scheduled_total,
            bootnode_reconnect_skipped_cooldown_total: inner
                .bootnode_reconnect_skipped_cooldown_total,
            bootnode_reconnect_forced_from_cooldown_total: inner
                .bootnode_reconnect_forced_from_cooldown_total,
            bootnode_reconnect_success_total: inner.bootnode_reconnect_success_total,
            isolated_bootnode_reconnect_active: isolated_bootnode_reconnect_active(&inner),
            peer_zero_count_duration_seconds: inner
                .peer_zero_since_unix
                .map(|since| now_unix().saturating_sub(since))
                .unwrap_or(0),
            peer_zero_reconnect_attempt_total: inner.peer_zero_reconnect_attempt_total,
            peer_zero_reconnect_success_total: inner.peer_zero_reconnect_success_total,
            peer_reconnect_suppressed_by_cooldown_total: inner
                .peer_reconnect_suppressed_by_cooldown_total,
            peer_reconnect_suppressed_by_rate_limit_total: inner
                .peer_reconnect_suppressed_by_rate_limit_total,
            peer_min_target_recovered_total: inner.peer_min_target_recovered_total,
            last_peer_reconnect_blocked_reason: inner.last_peer_reconnect_blocked_reason.clone(),
            bootnode_next_redial_at: inner.bootnode_next_redial_at.clone(),
            bootnode_redial_backoff_secs: inner.bootnode_redial_backoff_secs.clone(),
            last_bootnode_dial_error: inner.last_bootnode_dial_error.clone(),
            gossipsub_peer_count: inner.active_connections.len(),
            subscribed_topics: inner.topics.clone(),
            connection_established_total: inner.connection_established_total,
            connection_closed_total: inner.connection_closed_total,
            last_connection_closed_reason: inner.last_connection_closed_reason.clone(),
            disconnect_reason_counts: inner.disconnect_reason_counts.clone(),
            peer_lifecycle_event_counters: inner.peer_lifecycle_event_counters.clone(),
            last_error_by_peer: inner.last_error_by_peer.clone(),
            inbound_peer_final_state,
            outbound_peer_final_state,
            asymmetric_connectivity_diagnostics,
            inbound_connections_not_counted,
            bootnode_peer_accounting_mismatch,
            bootnode_inbound_peers_counted,
            bootnode_inbound_connections_seen_total: inner.bootnode_inbound_connections_seen_total,
            bootnode_inbound_not_promoted_total: inner.bootnode_inbound_not_promoted_total,
            private_topology_asymmetric_peer_count_total: inner
                .private_topology_asymmetric_peer_count_total,
            peer_reports_connected_to_bootnode_but_bootnode_reports_zero_total: inner
                .peer_reports_connected_to_bootnode_but_bootnode_reports_zero_total,
            p2p_identity_path: inner.p2p_identity_path.clone(),
            p2p_identity_loaded_existing: inner.p2p_identity_loaded_existing,
            p2p_identity_created_new: inner.p2p_identity_created_new,
            p2p_peer_id_changed_since_previous_start: inner
                .p2p_peer_id_changed_since_previous_start,
            configured_bootnode_peer_ids: inner
                .bootnodes_configured
                .iter()
                .filter_map(|addr| parse_bootnode_multiaddr(addr).map(|(peer, _)| peer.to_string()))
                .collect(),
            known_network_peers: inner.peer_book.keys().cloned().collect(),
            sync_known_peers: inner.connected_peers.clone(),
            direct_request_capable_peers: inner.active_connections.keys().cloned().collect(),
            connected_request_capable_session_peers: inner
                .active_connections
                .iter()
                .filter_map(|(peer, count)| (*count > 0).then_some(peer.clone()))
                .collect(),
            remote_selected_tip_inventory: remote_tip_inventory_snapshot(&mut inner),
            local_tip_inventory_generated_total: inner.local_tip_inventory_generation,
            local_tip_inventory_sent_total: inner.local_tip_inventory_sent_total.clone(),
            remote_tip_inventory_received_total: inner.remote_tip_inventory_received_total.clone(),
            remote_tip_inventory_accepted_total: inner.remote_tip_inventory_accepted_total,
            remote_tip_inventory_rejected_total: inner.remote_tip_inventory_rejected_total.clone(),
            remote_tip_inventory_replaced_total: inner.remote_tip_inventory_replaced_total,
            remote_tip_inventory_pruned_total: inner.remote_tip_inventory_pruned_total.clone(),
            remote_tip_inventory_current_entries: inner.remote_selected_tip_inventory.len(),
            getblock_requests_received_total: inner.getblock_requests_received_total,
            getblock_responses_blockdata_sent_total: inner.getblock_responses_blockdata_sent_total,
            getblock_responses_not_found_sent_total: inner.getblock_responses_not_found_sent_total,
            getblock_response_send_failed_total: inner.getblock_response_send_failed_total,
            getblock_requests_received_by_connection_direction: inner
                .getblock_requests_received_by_connection_direction
                .clone(),
            getblock_requests_sent_total: inner.getblock_requests_sent_total,
            getblock_responses_correlated_total: inner.getblock_responses_correlated_total,
            peer_addressed_getblock_sent_total: inner.peer_addressed_getblock_sent_total,
            peer_addressed_getblock_response_total: inner.peer_addressed_getblock_response_total,
            generic_getblock_response_total: inner.generic_getblock_response_total,
            wrong_peer_response_total: inner.wrong_peer_response_total,
            wrong_hash_response_total: inner.wrong_hash_response_total,
            peer_addressed_getblock_timeout_total: inner.peer_addressed_getblock_timeout_total,
            peer_addressed_getblock_transport_error_total: inner
                .peer_addressed_getblock_transport_error_total,
            unsolicited_blockdata_total: inner.unsolicited_blockdata_total,
            duplicate_correlated_response_total: inner.duplicate_correlated_response_total,
            unknown_request_response_total: inner.unknown_request_response_total,
            inbound_unique_block_budget_shed_total: inner.inbound_unique_block_budget_shed_total,
            gossip_relay_withheld_total: inner.gossip_relay_withheld_total,
            gossip_relay_transit_answers_forwarded_total: inner
                .gossip_relay_transit_answers_forwarded_total,
            generic_getblock_registrations_committed_total: inner
                .generic_getblock_registrations_committed_total,
            generic_getblock_registrations_consumed_total: inner
                .generic_getblock_registrations_consumed_total,
            generic_getblock_exempt_saturated_deliveries_total: inner
                .generic_getblock_exempt_saturated_deliveries_total,
            generic_getblock_released_total: inner.generic_getblock_released_total,
            generic_getblock_registrations_held: inner.generic_getblock_registrations.len() as u64,
        })
    }
}

#[derive(Clone)]

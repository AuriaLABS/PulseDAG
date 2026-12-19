use std::collections::{HashMap, HashSet};

use super::{InboundQueueStatus, PulseHash, RankedSyncPeer, COMPACT_RELAY_TRANSPORT_MAX_BYTES_V1};

#[derive(Debug, Clone, Default)]
pub struct PeerScoreComponents {
    pub base_score: i32,
    pub recent_block_bonus: i64,
    pub recent_rate_limit_penalty: i64,
    pub connection_age_bonus: i64,
    pub failure_penalty: i64,
    pub bounded_score: i64,
}

#[derive(Debug, Clone)]
pub struct PeerRecoveryStatus {
    pub peer_id: String,
    pub chain_id: Option<String>,
    pub chain_id_compatible: bool,
    pub last_activity_unix: Option<u64>,
    pub score: i32,
    pub fail_streak: u32,
    pub lifecycle_tier: String,
    pub recovery_tier: String,
    pub recovery_reason: Option<String>,
    pub connected: bool,
    pub last_seen_unix: Option<u64>,
    pub last_successful_connect_unix: Option<u64>,
    pub next_retry_unix: u64,
    pub reconnect_attempts: u64,
    pub recovery_success_count: u64,
    pub last_recovery_unix: Option<u64>,
    pub recent_failures_unix: Vec<u64>,
    pub cooldown_suppressed_count: u64,
    pub flap_suppressed_count: u64,
    pub flap_events: u32,
    pub suppression_until_unix: Option<u64>,
    pub last_error: Option<String>,
    pub last_error_unix: Option<u64>,
    pub last_error_source: Option<String>,
    pub health_states: Vec<String>,
    pub eligible_for_sync: bool,
    pub last_successful_block_unix: Option<u64>,
    pub last_rate_limited_unix: Option<u64>,
    pub connection_age_secs: Option<u64>,
    pub score_components: PeerScoreComponents,
}

#[derive(Debug, Clone)]
pub struct PeerConnectionFinalState {
    pub peer_id: String,
    pub direction: String,
    pub state: String,
    pub active_connections: usize,
    pub last_event_unix: Option<u64>,
    pub last_error: Option<String>,
    pub last_disconnect_reason: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SeenCacheEntry {
    pub message_id: String,
    pub block_hash: Option<String>,
    pub txid: Option<String>,
    pub first_seen_unix: u64,
    pub last_seen_unix: u64,
    pub peer_source: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerAccountingSnapshot {
    pub peer_count: usize,
    pub connected_peer_count: usize,
    pub lifecycle_connected_peer_count: usize,
    pub inbound_peer_count: usize,
    pub outbound_peer_count: usize,
    pub direction_unknown_count: usize,
    pub configured_bootnodes_total: usize,
    pub bootnode_connected_total: usize,
    pub bootnode_root_topology: bool,
    pub zero_peer_recovery_active: bool,
    pub peer_count_source: String,
    pub explanation: String,
}

pub fn peer_accounting_snapshot(status: &P2pStatus) -> PeerAccountingSnapshot {
    let inbound_peer_count = status
        .inbound_peer_final_state
        .iter()
        .filter(|peer| peer.state == "connected" && peer.active_connections > 0)
        .count();
    let outbound_peer_count = status
        .outbound_peer_final_state
        .iter()
        .filter(|peer| peer.state == "connected" && peer.active_connections > 0)
        .count();
    let lifecycle_connected_peer_count = status
        .active_connections_by_peer
        .values()
        .filter(|connections| **connections > 0)
        .count();
    let connected_peer_ids: HashSet<String> = status.connected_peers.iter().cloned().collect();
    let directed_peer_ids: HashSet<String> = status
        .inbound_peer_final_state
        .iter()
        .chain(status.outbound_peer_final_state.iter())
        .filter(|peer| peer.state == "connected" && peer.active_connections > 0)
        .map(|peer| peer.peer_id.clone())
        .collect();
    let direction_unknown_count = connected_peer_ids.difference(&directed_peer_ids).count();
    let zero_peer_recovery_active = status.connected_peers.is_empty()
        && (status.peer_zero_count_duration_seconds > 0
            || status.peer_zero_reconnect_attempt_total > 0
            || status.isolated_bootnode_reconnect_active
            || lifecycle_connected_peer_count > 0);
    let bootnode_root_topology =
        status.bootnodes_configured.is_empty() && !status.listening.is_empty();
    let effective_connected_peer_count = if bootnode_root_topology && inbound_peer_count > 0 {
        status.connected_peers.len().max(inbound_peer_count)
    } else {
        status.connected_peers.len()
    };
    let explanation = if bootnode_root_topology
        && inbound_peer_count > 0
        && status.connected_peers.is_empty()
    {
        "bootnode/root topology has inbound lifecycle connections, but peer_count remains zero until peers are eligible for connected_peers after chain-compatibility, health, and recovery accounting"
    } else if lifecycle_connected_peer_count > 0 && status.connected_peers.is_empty() {
        "lifecycle connections exist, but no peers are eligible for connected_peers because they are incompatible, disconnected in health, or suppressed by recovery accounting"
    } else {
        "peer_count reports eligible real-network connected peers after lifecycle, chain-compatibility, and recovery accounting"
    };

    PeerAccountingSnapshot {
        peer_count: effective_connected_peer_count,
        connected_peer_count: effective_connected_peer_count,
        lifecycle_connected_peer_count,
        inbound_peer_count,
        outbound_peer_count,
        direction_unknown_count,
        configured_bootnodes_total: status.bootnodes_configured.len(),
        bootnode_connected_total: status.bootnodes_connected.len(),
        bootnode_root_topology,
        zero_peer_recovery_active,
        peer_count_source: if bootnode_root_topology && inbound_peer_count > 0 {
            "eligible_or_inbound_bootnode_peers"
        } else {
            "eligible_connected_peers"
        }
        .to_string(),
        explanation: explanation.to_string(),
    }
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct RemoteSelectedTipStatus {
    pub peer_id: String,
    pub connection_generation: u64,
    pub chain_id: String,
    pub selected_tip: Option<PulseHash>,
    pub selected_height: u64,
    pub selected_blue_score: Option<u64>,
    pub ordered_dag_tip: Option<PulseHash>,
    pub state_root_digest: Option<String>,
    pub observed_at_unix: u64,
    // Locally measured authenticated-message receipt, NEVER supplied by
    // the remote inventory. Only this timestamp can authorize freshness.
    #[serde(default)]
    pub received_at_unix: u64,
    pub inventory_generation: u64,
    pub age_secs: u64,
    pub direct_request_capable: bool,
    pub connected: bool,
}



#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactRelayTransportTelemetryV1 {
    pub outbound_carriers_encoded_total: u64,
    pub inbound_carriers_accepted_total: u64,
    pub outbound_encoded_bytes_total: u64,
    pub inbound_accepted_bytes_total: u64,
    pub outbound_capability_messages_total: u64,
    pub inbound_capability_messages_total: u64,
    pub outbound_announcements_total: u64,
    pub inbound_announcements_total: u64,
    pub outbound_body_requests_total: u64,
    pub inbound_body_requests_total: u64,
    pub outbound_body_responses_total: u64,
    pub inbound_body_responses_total: u64,
    pub decode_failures_total: u64,
    pub max_carrier_bytes: usize,
}

impl Default for CompactRelayTransportTelemetryV1 {
    fn default() -> Self {
        Self {
            outbound_carriers_encoded_total: 0,
            inbound_carriers_accepted_total: 0,
            outbound_encoded_bytes_total: 0,
            inbound_accepted_bytes_total: 0,
            outbound_capability_messages_total: 0,
            inbound_capability_messages_total: 0,
            outbound_announcements_total: 0,
            inbound_announcements_total: 0,
            outbound_body_requests_total: 0,
            inbound_body_requests_total: 0,
            outbound_body_responses_total: 0,
            inbound_body_responses_total: 0,
            decode_failures_total: 0,
            max_carrier_bytes: COMPACT_RELAY_TRANSPORT_MAX_BYTES_V1,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct P2pStatus {
    /// Bounded inbound event queue accounting (see `inbound_bounds`).
    pub inbound_queue: InboundQueueStatus,
    /// Inbound messages refused before decoding for exceeding the size limit
    /// of their message kind.
    pub inbound_oversized_rejected_total: u64,
    pub chain_id: String,
    pub mode: String,
    pub peer_id: String,
    pub listening: Vec<String>,
    pub connected_peers: Vec<String>,
    pub topics: Vec<String>,
    pub mdns: bool,
    pub kademlia: bool,
    pub broadcasted_messages: usize,
    pub publish_attempts: usize,
    pub seen_message_ids: usize,
    pub queued_messages: usize,
    pub queued_block_messages: usize,
    pub queued_non_block_messages: usize,
    pub queue_max_depth: usize,
    pub dequeued_block_messages: usize,
    pub dequeued_non_block_messages: usize,
    pub queue_block_priority_picks: usize,
    pub queue_priority_tx_lane_picks: usize,
    pub queue_standard_tx_lane_picks: usize,
    pub queue_non_block_fair_picks: usize,
    pub queue_starvation_relief_picks: usize,
    pub queue_backpressure_drops: usize,
    pub inbound_messages: usize,
    pub compact_relay_transport: CompactRelayTransportTelemetryV1,
    pub runtime_started: bool,
    pub runtime_mode_detail: String,
    pub swarm_events_seen: usize,
    pub subscriptions_active: usize,
    pub remote_sync_subscribed_peer_ids: Vec<String>,
    pub remote_sync_subscription_events_total: u64,
    pub remote_sync_unsubscription_events_total: u64,
    pub last_message_kind: Option<String>,
    pub last_swarm_event: Option<String>,
    pub per_topic_publishes: HashMap<String, usize>,
    pub inbound_decode_failed: usize,
    pub inbound_chain_mismatch_dropped: usize,
    pub inbound_duplicates_suppressed: usize,
    pub outbound_duplicates_suppressed: usize,
    pub inv_blocks_received: usize,
    pub inv_hashes_known: usize,
    pub inv_hashes_requested: usize,
    pub header_requests_received: u64,
    pub header_requests_sent: u64,
    pub headers_received: u64,
    pub headers_sent: u64,
    pub headers_announced: u64,
    pub dependency_fetches_scheduled: u64,
    pub parent_first_fetches: u64,
    pub relay_loop_prevented: usize,
    pub seen_cache_ttl_secs: u64,
    pub recovery_rebroadcast_ttl_secs: u64,
    pub max_inventory_length: usize,
    pub max_request_fanout: usize,
    pub tx_inbound_received: usize,
    pub tx_inbound_accepted: usize,
    pub tx_inbound_duplicate: usize,
    pub tx_inbound_invalid: usize,
    pub tx_relayed: usize,
    pub tx_relay_suppressed_budget: usize,
    pub tx_relay_suppressed_duplicate: usize,
    pub tx_outbound_duplicates_suppressed: usize,
    pub tx_outbound_first_seen_relayed: usize,
    pub tx_outbound_recovery_relayed: usize,
    pub tx_outbound_priority_relayed: usize,
    pub tx_outbound_budget_suppressed: usize,
    pub tx_outbound_recovery_budget_suppressed: usize,
    pub block_outbound_duplicates_suppressed: usize,
    pub block_outbound_first_seen_relayed: usize,
    pub block_outbound_recovery_relayed: usize,
    pub last_drop_reason: Option<String>,
    pub peer_reconnect_attempts: u64,
    pub peer_recovery_success_count: u64,
    pub last_peer_recovery_unix: Option<u64>,
    pub peer_cooldown_suppressed_count: u64,
    pub peer_flap_suppressed_count: u64,
    pub peer_message_rate_limited_count: u64,
    pub peer_effective_count: usize,
    pub peer_min_target_missed_total: u64,
    pub peer_min_target_reconnect_attempt_total: u64,
    pub peer_min_target_reconnect_success_total: u64,
    pub peer_below_target_duration_seconds: u64,
    pub peer_below_target_blocked_reason: Option<String>,
    pub peer_recovery_state: String,
    pub peer_cooldown_bypassed_for_connectivity_total: u64,
    pub peer_rate_limit_recovery_suppressed_total: u64,
    pub peer_rate_limit_by_kind_total: HashMap<String, u64>,
    pub message_rate_limited_total: HashMap<String, u64>,
    pub recovery_queue_depth: usize,
    pub recovery_queue_dropped_total: u64,
    pub recovery_queue_delayed_total: u64,
    pub requested_blockdata_rate_limited_total: u64,
    pub unsolicited_blockdata_rate_limited_total: u64,
    pub peer_health_penalty_total: HashMap<String, u64>,
    pub peer_suppressed_dial_count: u64,
    pub peers_under_cooldown: usize,
    pub peers_under_flap_guard: usize,
    pub peer_lifecycle_healthy: usize,
    pub peer_lifecycle_watch: usize,
    pub peer_lifecycle_degraded: usize,
    pub peer_lifecycle_cooldown: usize,
    pub peer_lifecycle_recovering: usize,
    pub peer_retention_active_total: usize,
    pub peer_retention_recovering_total: usize,
    pub peer_retention_cooldown_total: usize,
    pub peer_sync_eligible_total: usize,
    pub peer_sync_suppressed_total: usize,
    pub degraded_mode: String,
    pub connection_shaping_active: bool,
    pub peer_recovery: Vec<PeerRecoveryStatus>,
    pub sync_candidates: Vec<RankedSyncPeer>,
    pub selected_sync_peer: Option<String>,
    pub connection_slot_budget: usize,
    pub connected_slots_in_use: usize,
    pub available_connection_slots: usize,
    pub sync_selection_sticky_until_unix: Option<u64>,
    pub topology_bucket_count: usize,
    pub topology_distinct_buckets: usize,
    pub topology_dominant_bucket_share_bps: u16,
    pub topology_diversity_score_bps: u16,
    pub blocks_requested: u64,
    pub blocks_received: u64,
    pub invalid_blocks_received: u64,
    pub orphan_blocks_received: u64,
    pub duplicate_blocks_received: u64,
    pub peer_penalties: u64,
    pub active_connections_by_peer: HashMap<String, usize>,
    pub active_connection_total: usize,
    pub last_connection_established_peer: Option<String>,
    pub last_connection_closed_peer: Option<String>,
    pub last_connection_closed_remaining_count: Option<usize>,
    pub last_outgoing_connection_error_peer: Option<String>,
    pub last_incoming_connection_error_peer: Option<String>,
    pub last_dial_error: Option<String>,
    pub last_disconnect_reason: Option<String>,
    pub last_peer_state_transition: Option<String>,
    pub bootstrap_dial_attempts: u64,
    pub bootstrap_dial_successes: u64,
    pub bootstrap_dial_failures: u64,
    pub bootstrap_connected_peer_ids: Vec<String>,
    pub bootnodes_configured: Vec<String>,
    pub bootnodes_connected: Vec<String>,
    pub pending_bootnode_dials: Vec<String>,
    pub bootnode_redial_attempts: u64,
    pub bootnode_redial_successes: u64,
    pub bootnode_redial_failures: u64,
    pub bootnode_reconnect_scheduled_total: u64,
    pub bootnode_reconnect_skipped_cooldown_total: u64,
    pub bootnode_reconnect_forced_from_cooldown_total: u64,
    pub bootnode_reconnect_success_total: u64,
    pub isolated_bootnode_reconnect_active: bool,
    pub peer_zero_count_duration_seconds: u64,
    pub peer_zero_reconnect_attempt_total: u64,
    pub peer_zero_reconnect_success_total: u64,
    pub peer_reconnect_suppressed_by_cooldown_total: u64,
    pub peer_reconnect_suppressed_by_rate_limit_total: u64,
    pub peer_min_target_recovered_total: u64,
    pub last_peer_reconnect_blocked_reason: Option<String>,
    pub bootnode_next_redial_at: HashMap<String, u64>,
    pub bootnode_redial_backoff_secs: HashMap<String, u64>,
    pub last_bootnode_dial_error: Option<String>,
    pub gossipsub_peer_count: usize,
    pub subscribed_topics: Vec<String>,
    pub connection_established_total: u64,
    pub connection_closed_total: u64,
    pub last_connection_closed_reason: Option<String>,
    pub disconnect_reason_counts: HashMap<String, u64>,
    pub peer_lifecycle_event_counters: HashMap<String, u64>,
    pub last_error_by_peer: HashMap<String, String>,
    pub inbound_peer_final_state: Vec<PeerConnectionFinalState>,
    pub outbound_peer_final_state: Vec<PeerConnectionFinalState>,
    pub asymmetric_connectivity_diagnostics: Vec<String>,
    pub inbound_connections_not_counted: usize,
    pub bootnode_peer_accounting_mismatch: bool,
    pub bootnode_inbound_peers_counted: usize,
    pub bootnode_inbound_connections_seen_total: u64,
    pub bootnode_inbound_not_promoted_total: u64,
    pub private_topology_asymmetric_peer_count_total: u64,
    pub peer_reports_connected_to_bootnode_but_bootnode_reports_zero_total: u64,
    pub p2p_identity_path: Option<String>,
    pub p2p_identity_loaded_existing: bool,
    pub p2p_identity_created_new: bool,
    pub p2p_peer_id_changed_since_previous_start: bool,
    pub configured_bootnode_peer_ids: Vec<String>,
    pub known_network_peers: Vec<String>,
    pub sync_known_peers: Vec<String>,
    pub direct_request_capable_peers: Vec<String>,
    pub connected_request_capable_session_peers: Vec<String>,
    pub remote_selected_tip_inventory: Vec<RemoteSelectedTipStatus>,
    pub local_tip_inventory_generated_total: u64,
    pub local_tip_inventory_sent_total: HashMap<String, u64>,
    pub remote_tip_inventory_received_total: HashMap<String, u64>,
    pub remote_tip_inventory_accepted_total: u64,
    pub remote_tip_inventory_rejected_total: HashMap<String, u64>,
    pub remote_tip_inventory_replaced_total: u64,
    pub remote_tip_inventory_pruned_total: HashMap<String, u64>,
    pub remote_tip_inventory_current_entries: usize,
    pub getblock_requests_received_total: u64,
    pub getblock_responses_blockdata_sent_total: u64,
    pub getblock_responses_not_found_sent_total: u64,
    pub getblock_response_send_failed_total: u64,
    pub getblock_requests_received_by_connection_direction: HashMap<String, u64>,
    pub getblock_requests_sent_total: u64,
    pub getblock_responses_correlated_total: u64,
    pub peer_addressed_getblock_sent_total: u64,
    pub peer_addressed_getblock_response_total: u64,
    pub generic_getblock_response_total: u64,
    pub wrong_peer_response_total: u64,
    pub wrong_hash_response_total: u64,
    pub peer_addressed_getblock_timeout_total: u64,
    pub peer_addressed_getblock_transport_error_total: u64,
    pub unsolicited_blockdata_total: u64,
    pub duplicate_correlated_response_total: u64,
    pub unknown_request_response_total: u64,
    /// New inbound blocks dropped because the network-wide unique-block
    /// budget for the current window was exhausted.
    pub inbound_unique_block_budget_shed_total: u64,
    /// Gossip messages this node dropped and therefore did not forward (#1757).
    pub gossip_relay_withheld_total: u64,
    /// Dropped answers to GetBlock requests seen in transit, forwarded anyway
    /// so multi-hop recovery keeps working (#1757).
    pub gossip_relay_transit_answers_forwarded_total: u64,
    /// Dependency GetBlock registrations committed: the GetBlock was queued
    /// and the registration kept (refreshes included). A failed send counts
    /// nothing, although it still consumes a registration id.
    pub generic_getblock_registrations_committed_total: u64,
    /// Registrations consumed by a content-bound generic answer for the
    /// requested hash. Counted at consumption, before duplicate suppression
    /// and regardless of the budget, so it is not a delivery count.
    pub generic_getblock_registrations_consumed_total: u64,
    /// Non-duplicate answers delivered to the node through the registration
    /// exemption while the ordinary unique-block budget window was
    /// exhausted, i.e. answers the budget alone would have shed. Observed
    /// only: the budget is not touched.
    pub generic_getblock_exempt_saturated_deliveries_total: u64,
    /// Registrations retired because their request ended.
    pub generic_getblock_released_total: u64,
    /// Registrations held right now. Expired entries are pruned lazily, so
    /// this can include registrations past their TTL; it is not a count of
    /// live requests.
    pub generic_getblock_registrations_held: u64,
}

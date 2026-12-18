mod bootnodes;
mod getblock;
mod gossip_relay;
mod inbound_bounds;
mod live_compact_relay_v1;
mod live_fast_sync_v1;
mod live_protocol_sync_v1;
pub mod messages;
mod sync_state;

use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, SystemTime, UNIX_EPOCH};

use libp2p::futures::StreamExt;
use libp2p::gossipsub::{self, MessageAuthenticity, ValidationMode};
use libp2p::ping;
use libp2p::request_response;
use libp2p::swarm::{NetworkBehaviour, SwarmEvent};
use libp2p::{identity, Multiaddr, PeerId, SwarmBuilder};
use pulsedag_core::{
    compute_block_hash_v2,
    errors::PulseError,
    rank_sync_candidates,
    tx::{compute_txid, compute_txid_v2, TRANSACTION_VERSION_V1, TRANSACTION_VERSION_V2},
    types::{
        compute_block_hash, compute_merkle_root, Block, BlockHeader, Hash as PulseHash, Transaction,
    },
    RankedSyncPeer, SyncPeerCandidate, BLOCK_HEADER_VERSION_V1, BLOCK_HEADER_VERSION_V2,
};
use tokio::sync::mpsc;
use tokio::time::{sleep, Duration};

use crate::bootnodes::{
    is_configured_bootnode_peer, isolated_bootnode_reconnect_active, parse_bootnode_multiaddr,
    parse_bootstrap, record_bootnode_reconnect_schedule, should_force_bootnode_redial_for_peer,
};
#[cfg(test)]
use crate::getblock::peer_addressed_getblock_local_request_id;
pub use crate::getblock::PeerAddressedBlockRequest;
use crate::getblock::{
    clear_failed_gossipsub_getblock_publish, clear_failed_noise_getblock_local_request,
    direct_getblock_outbound_only_behaviour_v1, enforce_getblock_legacy_broadcast_policy,
    reject_legacy_getblock_gossip_when_direct_enabled,
    reserve_peer_addressed_getblock_local_request_id,
    summarize_unapproved_direct_getblock_event_v1, DirectGetBlockSwarmBehaviourV1,
    OutstandingGetBlockRequest, DIRECT_GETBLOCK_LIVE_REQUESTS_ENABLED,
};
pub use crate::inbound_bounds::{
    inbound_channel, inbound_event_weight, inbound_message_byte_limit,
    inbound_message_size_allowed, peek_network_message_variant, InboundQueueAccount,
    InboundQueueStatus, InboundReceiver, InboundSendError, InboundSender,
    MAX_INBOUND_QUEUED_EVENTS, MAX_INBOUND_QUEUED_WEIGHT, MAX_NON_BLOCK_MESSAGE_BYTES,
};
use crate::live_compact_relay_v1::{
    authorized_compact_relay_from_tip, dispatch_reconstructed_compact_block_v1,
    encode_compact_relay_for_transport, validate_compact_relay_send,
};
use crate::live_fast_sync_v1::{
    authorized_fast_sync_from_tip, encode_fast_sync_for_transport, validate_fast_sync_send,
};
use crate::live_protocol_sync_v1::{
    authorized_protocol_sync_from_tip, encode_protocol_sync_for_transport,
    protocol_sync_peer_is_authorized, validate_protocol_sync_send,
};
use crate::messages::capability_carrier_v1::ProtocolCapabilityTransportV1;
use crate::messages::compact_relay_carrier_v1::{
    CompactRelayCapabilitiesV1, CompactRelayWireV1, COMPACT_RELAY_TRANSPORT_MAX_BYTES_V1,
};
use crate::messages::compact_relay_runtime_v1::CompactRelayRuntimeSessionBookV1;
use crate::messages::direct_getblock_accepted_snapshot_v1::DirectGetBlockAcceptedSnapshotV1;
use crate::messages::direct_getblock_inbound_v1::DirectGetBlockInboundTicketV1;
use crate::messages::direct_getblock_response_channel_v1::DirectGetBlockLibp2pResponseChannelsV1;
use crate::messages::direct_getblock_swarm_bindings_v1::DirectGetBlockSwarmBindingsV1;
use crate::messages::fast_sync_carrier_v1::{FastSyncCapabilitiesV1, FastSyncWireV1};
use crate::messages::{
    build_compact_block_announcement_for_chain_v1, message_id_for_block, message_id_for_tx,
    topic_names, BlockHeaderAnnouncement, HeaderInventory, NetworkMessage, ProtocolCapabilitiesV1,
    ProtocolSyncWireV1, TipInventoryStatus,
};
pub use crate::sync_state::{
    evaluate_sync_state_machine, zero_peer_recovery_active, SyncStage, SyncStageStatus,
    SyncStateMachineInputs,
};

pub const P2P_MODE_MEMORY_SIMULATED: &str = "memory-simulated";
pub const P2P_MODE_LIBP2P_DEV_LOOPBACK_SKELETON: &str = "libp2p-dev-loopback-skeleton";
pub const P2P_MODE_LIBP2P_REAL: &str = "libp2p-real";
pub const DEFAULT_P2P_IDENTITY_FILE: &str = "p2p/identity.key";

pub fn mode_connected_peers_are_real_network(mode: &str) -> bool {
    mode == P2P_MODE_LIBP2P_REAL
}

pub fn connected_peers_semantics(mode: &str) -> &'static str {
    if mode_connected_peers_are_real_network(mode) {
        "real-network-connected-peers"
    } else {
        "simulated-or-internal-peer-observations"
    }
}

#[derive(Debug, Clone)]
pub struct P2pIdentityLoadResult {
    pub keypair: identity::Keypair,
    pub path: Option<PathBuf>,
    pub loaded_existing: bool,
    pub created_new: bool,
    pub peer_id_changed_since_previous_start: bool,
}

pub fn default_p2p_identity_path(data_dir: impl AsRef<Path>) -> PathBuf {
    data_dir.as_ref().join(DEFAULT_P2P_IDENTITY_FILE)
}

pub fn load_or_create_identity(path: Option<&Path>) -> Result<P2pIdentityLoadResult, PulseError> {
    let Some(path) = path else {
        return Ok(P2pIdentityLoadResult {
            keypair: identity::Keypair::generate_ed25519(),
            path: None,
            loaded_existing: false,
            created_new: true,
            peer_id_changed_since_previous_start: false,
        });
    };

    if path.exists() {
        let bytes = fs::read(path).map_err(|e| {
            PulseError::StorageError(format!(
                "failed reading p2p identity {}: {e}",
                path.display()
            ))
        })?;
        let keypair = identity::Keypair::from_protobuf_encoding(&bytes).map_err(|e| {
            PulseError::StorageError(format!(
                "failed decoding p2p identity {}; refusing to generate replacement: {e}",
                path.display()
            ))
        })?;
        return Ok(P2pIdentityLoadResult {
            keypair,
            path: Some(path.to_path_buf()),
            loaded_existing: true,
            created_new: false,
            peer_id_changed_since_previous_start: false,
        });
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            PulseError::StorageError(format!(
                "failed creating p2p identity directory {}: {e}",
                parent.display()
            ))
        })?;
    }
    let keypair = identity::Keypair::generate_ed25519();
    let bytes = keypair
        .to_protobuf_encoding()
        .map_err(|e| PulseError::StorageError(format!("failed encoding new p2p identity: {e}")))?;
    let tmp_path = path.with_extension(format!("key.tmp.{}.{}", std::process::id(), now_unix()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    {
        use std::io::Write;
        let mut file = options.open(&tmp_path).map_err(|e| {
            PulseError::StorageError(format!(
                "failed creating temporary p2p identity {}: {e}",
                tmp_path.display()
            ))
        })?;
        file.write_all(&bytes).map_err(|e| {
            PulseError::StorageError(format!(
                "failed writing temporary p2p identity {}: {e}",
                tmp_path.display()
            ))
        })?;
        file.sync_all().map_err(|e| {
            PulseError::StorageError(format!(
                "failed syncing temporary p2p identity {}: {e}",
                tmp_path.display()
            ))
        })?;
    }
    fs::rename(&tmp_path, path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        PulseError::StorageError(format!(
            "failed installing p2p identity {}: {e}",
            path.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(P2pIdentityLoadResult {
        keypair,
        path: Some(path.to_path_buf()),
        loaded_existing: false,
        created_new: true,
        peer_id_changed_since_previous_start: false,
    })
}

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

const TIP_INVENTORY_TTL_SECS: u64 = 10 * 60;

#[derive(Debug, Clone)]
struct RemoteTipInventoryEntry {
    status: RemoteSelectedTipStatus,
    last_seen_unix: u64,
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

pub trait P2pHandle: Send + Sync {
    fn configure_protocol_capabilities_v1(
        &self,
        _capabilities: ProtocolCapabilitiesV1,
    ) -> Result<(), PulseError> {
        Err(PulseError::Internal(
            "protocol-v2 capabilities are not supported by this p2p handle".into(),
        ))
    }
    fn local_protocol_capabilities_v1(&self) -> Result<Option<ProtocolCapabilitiesV1>, PulseError> {
        Ok(None)
    }
    fn protocol_sync_eligible_peers_v1(&self) -> Result<Vec<String>, PulseError> {
        Ok(Vec::new())
    }
    fn send_protocol_sync_v1(
        &self,
        _peer_id: &str,
        _wire: &ProtocolSyncWireV1,
    ) -> Result<(), PulseError> {
        Err(PulseError::Internal(
            "protocol-v2 sync transport is not supported by this p2p handle".into(),
        ))
    }
    fn configure_fast_sync_capabilities_v1(
        &self,
        _capabilities: FastSyncCapabilitiesV1,
    ) -> Result<(), PulseError> {
        Err(PulseError::Internal(
            "fast-sync capabilities are not supported by this p2p handle".into(),
        ))
    }
    fn fast_sync_eligible_peers_v1(&self) -> Result<Vec<String>, PulseError> {
        Ok(Vec::new())
    }
    fn send_fast_sync_v1(&self, _peer_id: &str, _wire: &FastSyncWireV1) -> Result<(), PulseError> {
        Err(PulseError::Internal(
            "fast-sync transport is not supported by this p2p handle".into(),
        ))
    }
    fn configure_compact_relay_capabilities_v1(
        &self,
        _capabilities: CompactRelayCapabilitiesV1,
    ) -> Result<(), PulseError> {
        Err(PulseError::Internal(
            "compact-relay capabilities are not supported by this p2p handle".into(),
        ))
    }
    fn compact_relay_eligible_peers_v1(&self) -> Result<Vec<String>, PulseError> {
        Ok(Vec::new())
    }
    fn send_compact_relay_v1(
        &self,
        _peer_id: &str,
        _wire: &CompactRelayWireV1,
    ) -> Result<(), PulseError> {
        Err(PulseError::Internal(
            "compact-relay transport is not supported by this p2p handle".into(),
        ))
    }
    fn submit_reconstructed_compact_block_v1(
        &self,
        _peer_id: &str,
        _block: &Block,
    ) -> Result<(), PulseError> {
        Err(PulseError::Internal(
            "compact-relay reconstructed block submission is not supported by this p2p handle"
                .into(),
        ))
    }
    fn send_compact_relay_full_block_fallback_v1(
        &self,
        request_hash: &PulseHash,
        block: Option<&Block>,
    ) -> Result<(), PulseError> {
        self.send_block_data(Some(request_hash), block)
    }
    fn broadcast_transaction(&self, tx: &Transaction) -> Result<(), PulseError>;
    fn broadcast_block(&self, block: &Block) -> Result<(), PulseError>;
    fn update_tip_inventory(&self, _inventory: TipInventoryStatus) -> Result<(), PulseError> {
        Ok(())
    }
    fn request_tips(&self) -> Result<(), PulseError> {
        Ok(())
    }
    fn send_tips(&self, _tips: &[PulseHash]) -> Result<(), PulseError> {
        Ok(())
    }
    fn request_block_headers(&self, _hashes: &[PulseHash]) -> Result<(), PulseError> {
        Ok(())
    }
    fn send_block_headers(&self, _headers: &[BlockHeaderAnnouncement]) -> Result<(), PulseError> {
        Ok(())
    }
    fn request_block_broadcast(&self, _hash: &PulseHash) -> Result<(), PulseError> {
        Ok(())
    }
    fn request_block(&self, hash: &PulseHash) -> Result<(), PulseError> {
        self.request_block_broadcast(hash)
    }
    /// Broadcast GetBlock for a block another received block depends on (a
    /// missing parent). Unlike `request_block`, the request is registered so
    /// a content-bound generic answer may bypass the inbound block budget.
    /// Requests whose only justification is a peer's claim (inventory, tips,
    /// headers, compact fallbacks) must use `request_block` instead.
    ///
    /// Returns the registration id, or `None` when nothing was registered
    /// (unsupported handle, non-canonical hash or full table).
    fn request_block_for_dependency(&self, hash: &PulseHash) -> Result<Option<u64>, PulseError> {
        self.request_block(hash).map(|()| None)
    }
    /// Drop the generic GetBlock registration `id` for `hash` because its
    /// request ended (the block arrived by another path, or the request
    /// ended without an answer). A newer registration of the same hash has
    /// a different id and is kept. The registration TTL remains the
    /// backstop.
    fn release_generic_getblock(&self, _hash: &PulseHash, _id: u64) -> Result<(), PulseError> {
        Ok(())
    }
    fn request_block_from(
        &self,
        _peer_id: &str,
        _hash: &PulseHash,
    ) -> Result<PeerAddressedBlockRequest, PulseError> {
        Err(PulseError::Internal(
            "peer-addressed GetBlock is not supported by this p2p handle".into(),
        ))
    }
    fn announce_block_inventory(&self, _hashes: &[PulseHash]) -> Result<(), PulseError> {
        Ok(())
    }
    fn request_headers(
        &self,
        _locator: &[PulseHash],
        _stop_hash: Option<&PulseHash>,
        _limit: usize,
    ) -> Result<(), PulseError> {
        Ok(())
    }
    fn request_headers_from(
        &self,
        _peer_id: &str,
        _request_id: &str,
        _locator: &[PulseHash],
        _stop_hash: Option<&PulseHash>,
        _limit: usize,
    ) -> Result<(), PulseError> {
        Err(PulseError::Internal(
            "peer-addressed GetHeaders is not supported by this p2p handle".into(),
        ))
    }
    fn send_headers(&self, _headers: &[HeaderInventory]) -> Result<(), PulseError> {
        Ok(())
    }
    fn send_headers_to(
        &self,
        _peer_id: &str,
        _request_id: &str,
        _headers: &[HeaderInventory],
    ) -> Result<(), PulseError> {
        Err(PulseError::Internal(
            "peer-addressed Headers is not supported by this p2p handle".into(),
        ))
    }
    fn send_block_data(
        &self,
        request_hash: Option<&PulseHash>,
        block: Option<&Block>,
    ) -> Result<(), PulseError> {
        self.send_block_data_with_request_id(None, request_hash, block)
    }
    fn send_block_data_with_request_id(
        &self,
        _request_id: Option<&str>,
        _request_hash: Option<&PulseHash>,
        _block: Option<&Block>,
    ) -> Result<(), PulseError> {
        Ok(())
    }
    /// Future authenticated request-response return path. Never turns a
    /// daemon snapshot into a Gossipsub BlockData publication.
    fn respond_authenticated_direct_getblock_snapshot(
        &self,
        _ticket: &DirectGetBlockInboundTicketV1,
        _snapshot: DirectGetBlockAcceptedSnapshotV1,
    ) -> Result<(), PulseError> {
        Err(PulseError::Internal(
            "authenticated direct GetBlock response unsupported".into(),
        ))
    }
    fn status(&self) -> Result<P2pStatus, PulseError>;
}

#[derive(Debug, Clone)]
pub struct Libp2pConfig {
    pub chain_id: String,
    pub listen_addr: String,
    pub bootstrap: Vec<String>,
    pub enable_mdns: bool,
    pub enable_kademlia: bool,
    pub connection_slot_budget: usize,
    pub sync_selection_stickiness_secs: u64,
    pub runtime: Libp2pRuntimeMode,
    pub identity_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Libp2pRuntimeMode {
    DevLoopbackSkeleton,
    RealSwarm,
}

#[derive(Debug, Clone)]
pub enum P2pMode {
    Memory {
        chain_id: String,
        peers: Vec<String>,
    },
    Libp2p(Libp2pConfig),
}

#[derive(Debug, Clone)]
pub enum InboundEvent {
    Transaction(Transaction),
    Block {
        peer_id: Option<String>,
        block: Block,
    },
    BlockAnnouncement {
        hash: String,
    },
    BlockInventory {
        hashes: Vec<PulseHash>,
    },
    GetTips,
    Tips {
        tips: Vec<PulseHash>,
    },
    GetHeaders {
        peer_id: Option<String>,
        request_id: Option<String>,
        locator: Vec<PulseHash>,
        stop_hash: Option<PulseHash>,
        limit: usize,
    },
    Headers {
        peer_id: Option<String>,
        request_id: Option<String>,
        headers: Vec<HeaderInventory>,
    },
    GetBlockHeaders {
        hashes: Vec<PulseHash>,
    },
    BlockHeaders {
        headers: Vec<BlockHeaderAnnouncement>,
    },
    GetBlock {
        hash: PulseHash,
        request_id: Option<String>,
    },
    /// Only a locally allocated token from the real Noise Swarm's one-shot
    /// inbound response channel may be delivered here (never wire JSON).
    AuthenticatedDirectGetBlockRequest {
        ticket: DirectGetBlockInboundTicketV1,
    },
    BlockDataMissing {
        hash: Option<PulseHash>,
        peer_id: Option<String>,
        request_id: Option<String>,
    },
    PeerConnected(String),
    PeerDisconnected(String),
    ProtocolSync {
        peer_id: String,
        wire: ProtocolSyncWireV1,
    },
    FastSync {
        peer_id: String,
        wire: FastSyncWireV1,
    },
    CompactRelay {
        peer_id: String,
        wire: CompactRelayWireV1,
    },
    CompactRelaySendFailed {
        peer_id: String,
        wire: CompactRelayWireV1,
        error: String,
    },
}

#[derive(Debug, Clone)]
enum OutboundMessage {
    Transaction(Transaction),
    Block(Block),
    CompactRelayReconstructedBlock {
        peer_id: String,
        block: Block,
    },
    CompactRelayBlockBatch {
        peer_ids: Vec<String>,
        wire: CompactRelayWireV1,
        fallback_block: Block,
    },
    GetTips,
    Tips(Vec<PulseHash>),
    InvBlock(Vec<PulseHash>),
    GetHeaders {
        locator: Vec<PulseHash>,
        stop_hash: Option<PulseHash>,
        limit: usize,
    },
    GetHeadersFrom {
        peer_id: String,
        request_id: String,
        locator: Vec<PulseHash>,
        stop_hash: Option<PulseHash>,
        limit: usize,
    },
    Headers(Vec<HeaderInventory>),
    HeadersTo {
        peer_id: String,
        request_id: String,
        headers: Vec<HeaderInventory>,
    },
    GetBlockHeaders(Vec<PulseHash>),
    BlockHeaders(Vec<BlockHeaderAnnouncement>),
    GetBlock(PulseHash),
    DirectGetBlockAcceptedSnapshot {
        ticket: DirectGetBlockInboundTicketV1,
        snapshot: DirectGetBlockAcceptedSnapshotV1,
    },
    GetBlockFrom {
        peer_id: String,
        hash: PulseHash,
        request_id: String,
    },
    BlockData {
        block: Option<Block>,
        request_id: Option<String>,
        request_hash: Option<PulseHash>,
    },
    ProtocolSync {
        peer_id: String,
        wire: ProtocolSyncWireV1,
    },
    FastSync {
        peer_id: String,
        wire: FastSyncWireV1,
    },
    CompactRelay {
        peer_id: String,
        wire: CompactRelayWireV1,
    },
}

pub struct P2pStack {
    pub handle: Arc<dyn P2pHandle>,
    pub inbound_rx: Option<InboundReceiver>,
}

#[derive(Default)]
struct InnerState {
    /// Accounting of the bounded inbound event queue, when this handle owns one.
    inbound_queue_account: Option<Arc<InboundQueueAccount>>,
    /// Inbound messages refused before decoding for exceeding the size limit
    /// of their message kind.
    inbound_oversized_rejected_total: u64,
    broadcasted_messages: usize,
    publish_attempts: usize,
    inbound_messages: usize,
    chain_id: String,
    protocol_capability_transport: ProtocolCapabilityTransportV1,
    compact_relay_runtime: CompactRelayRuntimeSessionBookV1,
    compact_relay_transport: CompactRelayTransportTelemetryV1,
    connected_peers: Vec<String>,
    seen_message_ids: HashSet<String>,
    queued_messages: usize,
    queued_block_messages: usize,
    queued_non_block_messages: usize,
    queue_max_depth: usize,
    dequeued_block_messages: usize,
    dequeued_non_block_messages: usize,
    queue_block_priority_picks: usize,
    queue_priority_tx_lane_picks: usize,
    queue_standard_tx_lane_picks: usize,
    queue_non_block_fair_picks: usize,
    queue_starvation_relief_picks: usize,
    queue_backpressure_drops: usize,
    topics: Vec<String>,
    mode: String,
    peer_id: String,
    listening: Vec<String>,
    mdns: bool,
    kademlia: bool,
    runtime_started: bool,
    runtime_mode_detail: String,
    swarm_events_seen: usize,
    subscriptions_active: usize,
    remote_sync_subscribed_peers: HashSet<String>,
    remote_sync_subscription_events_total: u64,
    remote_sync_unsubscription_events_total: u64,
    last_message_kind: Option<String>,
    last_swarm_event: Option<String>,
    per_topic_publishes: HashMap<String, usize>,
    inbound_decode_failed: usize,
    inbound_chain_mismatch_dropped: usize,
    inbound_duplicates_suppressed: usize,
    outbound_duplicates_suppressed: usize,
    inv_blocks_received: usize,
    inv_hashes_known: usize,
    inv_hashes_requested: usize,
    header_requests_received: u64,
    header_requests_sent: u64,
    headers_received: u64,
    headers_sent: u64,
    headers_announced: u64,
    block_headers_requested: u64,
    block_header_batches_received: u64,
    block_headers_received: u64,
    dependency_fetches_scheduled: u64,
    parent_first_fetches: u64,
    relay_loop_prevented: usize,
    tx_inbound_received: usize,
    tx_inbound_accepted: usize,
    tx_inbound_duplicate: usize,
    tx_inbound_invalid: usize,
    tx_inbound_rate_window_started_unix: u64,
    tx_inbound_rate_window_count: usize,
    inbound_unique_block_window_started_unix: u64,
    inbound_unique_block_window_count: usize,
    inbound_unique_block_budget_shed_total: u64,
    /// GetBlock requests seen in transit, answerable once each (#1757).
    transit_getblocks: gossip_relay::TransitGetBlocks,
    /// Set by dispatch when it dropped an answer to a transit request.
    gossip_relay_transit_answer: bool,
    gossip_relay_withheld_total: u64,
    gossip_relay_transit_answers_forwarded_total: u64,
    blocks_requested: u64,
    blocks_received: u64,
    invalid_blocks_received: u64,
    orphan_blocks_received: u64,
    duplicate_blocks_received: u64,
    peer_penalties: u64,
    tx_outbound_duplicates_suppressed: usize,
    tx_outbound_first_seen_relayed: usize,
    tx_outbound_recovery_relayed: usize,
    tx_outbound_priority_relayed: usize,
    tx_outbound_budget_suppressed: usize,
    tx_outbound_recovery_budget_suppressed: usize,
    block_outbound_duplicates_suppressed: usize,
    block_outbound_first_seen_relayed: usize,
    block_outbound_recovery_relayed: usize,
    last_drop_reason: Option<String>,
    inbound_seen_at_unix: HashMap<String, u64>,
    inbound_seen_cache: HashMap<String, SeenCacheEntry>,
    known_block_hashes: HashSet<String>,
    known_txids: HashSet<String>,
    outbound_tx_seen_at_unix: HashMap<String, u64>,
    outbound_block_seen_at_unix: HashMap<String, u64>,
    outbound_tx_recovery_relay_generation: HashMap<String, u64>,
    outbound_block_recovery_relay_generation: HashMap<String, u64>,
    recovery_rebroadcast_generation: u64,
    recovery_rebroadcast_until_unix: u64,
    recovery_rebroadcast_budget_window_started_unix: u64,
    recovery_rebroadcast_budget_used: usize,
    tx_budget_window_started_unix: u64,
    tx_budget_window_relays: usize,
    peer_book: HashMap<String, PeerHealth>,
    active_connections: HashMap<String, usize>,
    last_connection_established_peer: Option<String>,
    last_connection_closed_peer: Option<String>,
    last_connection_closed_remaining_count: Option<usize>,
    last_outgoing_connection_error_peer: Option<String>,
    last_incoming_connection_error_peer: Option<String>,
    last_dial_error: Option<String>,
    last_disconnect_reason: Option<String>,
    last_peer_state_transition: Option<String>,
    bootstrap_dial_attempts: u64,
    bootstrap_dial_successes: u64,
    bootstrap_dial_failures: u64,
    bootstrap_connected_peer_ids: Vec<String>,
    bootnodes_configured: Vec<String>,
    pending_bootnode_dials: HashSet<String>,
    bootnode_redial_attempts: u64,
    bootnode_redial_successes: u64,
    bootnode_redial_failures: u64,
    bootnode_reconnect_scheduled_total: u64,
    bootnode_reconnect_skipped_cooldown_total: u64,
    bootnode_reconnect_forced_from_cooldown_total: u64,
    bootnode_reconnect_success_total: u64,
    peer_zero_since_unix: Option<u64>,
    peer_zero_reconnect_pending: HashSet<String>,
    peer_zero_reconnect_attempt_total: u64,
    peer_zero_reconnect_success_total: u64,
    peer_reconnect_suppressed_by_cooldown_total: u64,
    peer_reconnect_suppressed_by_rate_limit_total: u64,
    peer_min_target_recovered_total: u64,
    last_peer_reconnect_blocked_reason: Option<String>,
    pending_bootnode_dial_started_at: HashMap<String, u64>,
    bootnode_next_redial_at: HashMap<String, u64>,
    bootnode_redial_backoff_secs: HashMap<String, u64>,
    last_bootnode_dial_error: Option<String>,
    connection_established_total: u64,
    connection_closed_total: u64,
    last_connection_closed_reason: Option<String>,
    disconnect_reason_counts: HashMap<String, u64>,
    peer_lifecycle_event_counters: HashMap<String, u64>,
    last_error_by_peer: HashMap<String, String>,
    peer_connection_final_state: HashMap<String, PeerConnectionFinalState>,
    bootnode_inbound_connections_seen_total: u64,
    bootnode_inbound_not_promoted_total: u64,
    private_topology_asymmetric_peer_count_total: u64,
    peer_reports_connected_to_bootnode_but_bootnode_reports_zero_total: u64,
    peer_state_path: Option<PathBuf>,
    peer_reconnect_attempts: u64,
    peer_recovery_success_count: u64,
    last_peer_recovery_unix: Option<u64>,
    peer_cooldown_suppressed_count: u64,
    peer_flap_suppressed_count: u64,
    peer_message_rate_limited_count: u64,
    peer_min_target_missed_total: u64,
    peer_min_target_reconnect_attempt_total: u64,
    peer_min_target_reconnect_success_total: u64,
    peer_below_target_since_unix: Option<u64>,
    peer_below_target_blocked_reason: Option<String>,
    peer_cooldown_bypassed_for_connectivity_total: u64,
    peer_rate_limit_recovery_suppressed_total: u64,
    peer_rate_limit_by_kind_total: HashMap<String, u64>,
    message_rate_limited_total: HashMap<String, u64>,
    recovery_queue_depth: usize,
    recovery_queue_dropped_total: u64,
    recovery_queue_delayed_total: u64,
    requested_blockdata_rate_limited_total: u64,
    unsolicited_blockdata_rate_limited_total: u64,
    peer_health_penalty_total: HashMap<String, u64>,
    peer_suppressed_dial_count: u64,
    connection_slot_budget: usize,
    sync_selection_stickiness_secs: u64,
    p2p_identity_path: Option<String>,
    p2p_identity_loaded_existing: bool,
    p2p_identity_created_new: bool,
    p2p_peer_id_changed_since_previous_start: bool,
    selected_sync_peer: Option<String>,
    sync_selection_sticky_until_unix: u64,
    getblock_requests_sent_total: u64,
    /// Hashes we requested with a generic GetBlock, by request time.
    generic_getblock_registrations: HashMap<String, GenericGetblockRegistration>,
    generic_getblock_next_registration_id: u64,
    generic_getblock_released_total: u64,
    generic_getblock_registrations_committed_total: u64,
    generic_getblock_registrations_consumed_total: u64,
    generic_getblock_exempt_saturated_deliveries_total: u64,
    // Identity allocator: never decrease on outbound queue rejection.
    peer_addressed_getblock_local_sequence: u64,
    getblock_responses_correlated_total: u64,
    generic_getblock_response_total: u64,
    wrong_peer_response_total: u64,
    wrong_hash_response_total: u64,
    outstanding_getblock_requests: HashMap<String, OutstandingGetBlockRequest>,
    peer_addressed_getblock_sent_total: u64,
    peer_addressed_getblock_response_total: u64,
    peer_addressed_getblock_timeout_total: u64,
    peer_addressed_getblock_transport_error_total: u64,
    unsolicited_blockdata_total: u64,
    duplicate_correlated_response_total: u64,
    unknown_request_response_total: u64,
    getblock_requests_received_total: u64,
    getblock_responses_blockdata_sent_total: u64,
    getblock_responses_not_found_sent_total: u64,
    getblock_response_send_failed_total: u64,
    getblock_requests_received_by_connection_direction: HashMap<String, u64>,
    local_tip_inventory: Option<TipInventoryStatus>,
    local_tip_inventory_generation: u64,
    remote_selected_tip_inventory: HashMap<String, RemoteTipInventoryEntry>,
    local_tip_inventory_sent_total: HashMap<String, u64>,
    remote_tip_inventory_received_total: HashMap<String, u64>,
    remote_tip_inventory_accepted_total: u64,
    remote_tip_inventory_rejected_total: HashMap<String, u64>,
    remote_tip_inventory_replaced_total: u64,
    remote_tip_inventory_pruned_total: HashMap<String, u64>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct PeerHealth {
    score: i32,
    fail_streak: u32,
    next_retry_unix: u64,
    connected: bool,
    last_seen_unix: Option<u64>,
    remote_chain_id: Option<String>,
    chain_id_compatible: bool,
    last_successful_connect_unix: Option<u64>,
    reconnect_attempts: u64,
    recovery_success_count: u64,
    last_recovery_unix: Option<u64>,
    last_failure_unix: Option<u64>,
    recent_failures_unix: Vec<u64>,
    flap_events: u32,
    suppressed_until_unix: u64,
    cooldown_suppressed_count: u64,
    flap_suppressed_count: u64,
    last_error: Option<String>,
    last_error_unix: Option<u64>,
    last_error_source: Option<String>,
    chain_mismatch_streak: u32,
    invalid_block_announce_streak: u32,
    inbound_window_started_unix: u64,
    inbound_window_count: usize,
    inbound_class_window_count: HashMap<String, usize>,
    dial_window_started_unix: u64,
    dial_attempts_in_window: usize,
    last_successful_block_unix: Option<u64>,
    last_rate_limited_unix: Option<u64>,
}

impl Default for PeerHealth {
    fn default() -> Self {
        Self {
            score: 100,
            fail_streak: 0,
            next_retry_unix: 0,
            connected: false,
            last_seen_unix: None,
            remote_chain_id: None,
            chain_id_compatible: true,
            last_successful_connect_unix: None,
            reconnect_attempts: 0,
            recovery_success_count: 0,
            last_recovery_unix: None,
            last_failure_unix: None,
            recent_failures_unix: vec![],
            flap_events: 0,
            suppressed_until_unix: 0,
            cooldown_suppressed_count: 0,
            flap_suppressed_count: 0,
            last_error: None,
            last_error_unix: None,
            last_error_source: None,
            chain_mismatch_streak: 0,
            invalid_block_announce_streak: 0,
            inbound_window_started_unix: 0,
            inbound_window_count: 0,
            inbound_class_window_count: HashMap::new(),
            dial_window_started_unix: 0,
            dial_attempts_in_window: 0,
            last_successful_block_unix: None,
            last_rate_limited_unix: None,
        }
    }
}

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
pub struct Libp2pHandle {
    inner: Arc<Mutex<InnerState>>,
    outbound_tx: mpsc::UnboundedSender<OutboundMessage>,
}

impl Libp2pHandle {
    pub fn new(cfg: Libp2pConfig) -> Result<(Self, InboundReceiver), PulseError> {
        let identity = load_or_create_identity(cfg.identity_path.as_deref())?;
        let local_key = identity.keypair.clone();
        let peer_id = local_key.public().to_peer_id();
        let topics = topic_names(&cfg.chain_id);
        let topic_objs = topics
            .iter()
            .map(|t| gossipsub::IdentTopic::new(t.clone()))
            .collect::<Vec<_>>();

        let (outbound_tx, outbound_rx) = mpsc::unbounded_channel::<OutboundMessage>();
        let (inbound_tx, inbound_rx) = inbound_channel();

        let real_network_connectivity = matches!(cfg.runtime, Libp2pRuntimeMode::RealSwarm);
        let (mode, runtime_mode_detail) = match cfg.runtime {
            Libp2pRuntimeMode::DevLoopbackSkeleton => (
                P2P_MODE_LIBP2P_DEV_LOOPBACK_SKELETON.to_string(),
                "swarm-poll-loop-skeleton".to_string(),
            ),
            Libp2pRuntimeMode::RealSwarm => (
                P2P_MODE_LIBP2P_REAL.to_string(),
                "swarm-poll-loop-real".to_string(),
            ),
        };
        let peer_book = parse_bootstrap(&cfg.bootstrap)
            .into_iter()
            .map(|(peer_id, _)| {
                let mut health = PeerHealth::default();
                if real_network_connectivity {
                    health.connected = false;
                }
                (peer_id.to_string(), health)
            })
            .collect();
        let mut state = InnerState {
            chain_id: cfg.chain_id.clone(),
            mode,
            runtime_mode_detail,
            peer_id: peer_id.to_string(),
            listening: vec![cfg.listen_addr.clone()],
            peer_book,
            active_connections: HashMap::new(),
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
            bootstrap_connected_peer_ids: Vec::new(),
            bootnodes_configured: cfg.bootstrap.clone(),
            p2p_identity_path: identity.path.as_ref().map(|p| p.display().to_string()),
            p2p_identity_loaded_existing: identity.loaded_existing,
            p2p_identity_created_new: identity.created_new,
            p2p_peer_id_changed_since_previous_start: identity.peer_id_changed_since_previous_start,
            bootnode_redial_attempts: 0,
            bootnode_redial_successes: 0,
            bootnode_redial_failures: 0,
            bootnode_reconnect_scheduled_total: 0,
            bootnode_reconnect_skipped_cooldown_total: 0,
            bootnode_reconnect_forced_from_cooldown_total: 0,
            bootnode_reconnect_success_total: 0,
            peer_zero_since_unix: None,
            peer_zero_reconnect_pending: HashSet::new(),
            peer_zero_reconnect_attempt_total: 0,
            peer_zero_reconnect_success_total: 0,
            peer_reconnect_suppressed_by_cooldown_total: 0,
            peer_reconnect_suppressed_by_rate_limit_total: 0,
            peer_min_target_recovered_total: 0,
            last_peer_reconnect_blocked_reason: None,
            pending_bootnode_dial_started_at: HashMap::new(),
            last_bootnode_dial_error: None,
            connection_established_total: 0,
            connection_closed_total: 0,
            last_connection_closed_reason: None,
            disconnect_reason_counts: HashMap::new(),
            peer_lifecycle_event_counters: HashMap::new(),
            last_error_by_peer: HashMap::new(),
            peer_connection_final_state: HashMap::new(),
            peer_state_path: peer_state_path(),
            connection_slot_budget: cfg.connection_slot_budget.max(1),
            sync_selection_stickiness_secs: cfg.sync_selection_stickiness_secs,
            inbound_queue_account: Some(Arc::clone(inbound_tx.account())),
            ..InnerState::default()
        };
        if let Some(path) = state.peer_state_path.as_ref() {
            for (peer, health) in load_peer_book(path) {
                state.peer_book.insert(peer, health);
            }
        }
        if real_network_connectivity {
            for health in state.peer_book.values_mut() {
                health.connected = false;
            }
        }
        refresh_connected_peers_from_health(&mut state);
        state.topics = topics.clone();
        state.subscriptions_active = topics.len();
        state.mdns = cfg.enable_mdns;
        state.kademlia = cfg.enable_kademlia;
        state.runtime_started = true;
        let inner = Arc::new(Mutex::new(state));

        match cfg.runtime {
            Libp2pRuntimeMode::DevLoopbackSkeleton => {
                tokio::spawn(run_libp2p_skeleton_runtime(
                    cfg,
                    peer_id,
                    topic_objs,
                    inner.clone(),
                    outbound_rx,
                    inbound_tx,
                ));
            }
            Libp2pRuntimeMode::RealSwarm => {
                tokio::spawn(run_libp2p_real_runtime(
                    cfg,
                    local_key,
                    topic_objs,
                    inner.clone(),
                    outbound_rx,
                    inbound_tx,
                ));
            }
        }

        Ok((Self { inner, outbound_tx }, inbound_rx))
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn next_local_tip_inventory(state: &mut InnerState, mut inventory: TipInventoryStatus) {
    state.local_tip_inventory_generation = state.local_tip_inventory_generation.saturating_add(1);
    inventory.inventory_generation = state.local_tip_inventory_generation;
    if inventory.observed_at_unix == 0 {
        inventory.observed_at_unix = now_unix();
    }
    state.local_tip_inventory = Some(inventory);
}

fn current_tip_inventory(state: &InnerState, chain_id: &str) -> Option<TipInventoryStatus> {
    state.local_tip_inventory.as_ref().map(|inventory| {
        let mut inventory = inventory.clone();
        inventory.chain_id = chain_id.to_string();
        inventory
    })
}

fn current_tip_inventory_for_send(
    state: &mut InnerState,
    chain_id: &str,
    message_kind: &str,
) -> Option<TipInventoryStatus> {
    let inventory = current_tip_inventory(state, chain_id);
    if inventory.is_some() {
        *state
            .local_tip_inventory_sent_total
            .entry(message_kind.to_string())
            .or_insert(0) += 1;
    }
    inventory
}

// A bounded periodic GetTips request must not reuse byte-identical gossip
// payloads for minutes after a real peer reconnects. Only re-observe the
// *existing* local selected tip with a fresh timestamp; never fabricate a
// different tip/height/work or rewrite the persisted inventory generation.
// This helper is diagnostic P2P discovery, NOT native-v3 block admission.
fn periodic_authenticated_get_tips_inventory(
    state: &mut InnerState,
    chain_id: &str,
    now: u64,
) -> Option<TipInventoryStatus> {
    let mut inventory = current_tip_inventory(state, chain_id)?;
    // Do not publish an empty/malformed inventory as fresh recovery evidence.
    // No canonical selected tip/height exists in an uninitialized node.
    if inventory.selected_tip.as_deref().is_none_or(str::is_empty)
        || inventory.selected_height.is_none()
        || !valid_tip_inventory_shape(&inventory)
        || now <= inventory.observed_at_unix
    {
        return None;
    }
    inventory.observed_at_unix = now;
    *state
        .local_tip_inventory_sent_total
        .entry("GetTips".to_string())
        .or_insert(0) += 1;
    Some(inventory)
}

fn valid_tip_inventory_shape(inventory: &TipInventoryStatus) -> bool {
    match (&inventory.selected_tip, inventory.selected_height) {
        (Some(tip), Some(_)) if !tip.is_empty() => true,
        (None, None) => true,
        _ => false,
    }
}

fn prune_remote_tip_inventory(state: &mut InnerState, now: u64) {
    let connected = state.active_connections.clone();
    let chain_id = state.chain_id.clone();
    let mut pruned_reasons = Vec::new();
    state.remote_selected_tip_inventory.retain(|peer, entry| {
        let keep = now.saturating_sub(entry.last_seen_unix) <= TIP_INVENTORY_TTL_SECS
            && entry.status.chain_id == chain_id;
        if !keep {
            let reason = if entry.status.chain_id != chain_id {
                "chain_mismatch"
            } else {
                "stale"
            };
            pruned_reasons.push(reason.to_string());
            return false;
        }
        let generation = connected.get(peer).copied().unwrap_or(0) as u64;
        entry.status.connected = generation > 0;
        entry.status.direct_request_capable = generation > 0;
        if generation > 0 {
            entry.status.connection_generation = generation;
        }
        true
    });
    for reason in pruned_reasons {
        *state
            .remote_tip_inventory_pruned_total
            .entry(reason)
            .or_insert(0) += 1;
    }
}

fn note_remote_tip_inventory(
    state: &mut InnerState,
    peer_id: &str,
    inventory: TipInventoryStatus,
    now: u64,
    message_kind: &str,
) -> bool {
    *state
        .remote_tip_inventory_received_total
        .entry(message_kind.to_string())
        .or_insert(0) += 1;
    if inventory.chain_id != state.chain_id || !valid_tip_inventory_shape(&inventory) {
        let reason = if inventory.chain_id != state.chain_id {
            "chain_mismatch"
        } else {
            "invalid_shape"
        };
        *state
            .remote_tip_inventory_rejected_total
            .entry(reason.to_string())
            .or_insert(0) += 1;
        return false;
    }
    let connection_generation = state.active_connections.get(peer_id).copied().unwrap_or(0) as u64;
    let selected_height = inventory.selected_height.unwrap_or(0);
    let replacement_is_fresher = state
        .remote_selected_tip_inventory
        .get(peer_id)
        .map(|current| {
            inventory.inventory_generation > current.status.inventory_generation
                || (inventory.inventory_generation == current.status.inventory_generation
                    && inventory.observed_at_unix > current.status.observed_at_unix)
        })
        .unwrap_or(true);
    if replacement_is_fresher {
        if state.remote_selected_tip_inventory.contains_key(peer_id) {
            state.remote_tip_inventory_replaced_total =
                state.remote_tip_inventory_replaced_total.saturating_add(1);
        }
        state.remote_selected_tip_inventory.insert(
            peer_id.to_string(),
            RemoteTipInventoryEntry {
                last_seen_unix: now,
                status: RemoteSelectedTipStatus {
                    peer_id: peer_id.to_string(),
                    connection_generation,
                    chain_id: inventory.chain_id,
                    selected_tip: inventory.selected_tip,
                    selected_height,
                    selected_blue_score: inventory.selected_blue_score,
                    ordered_dag_tip: inventory.ordered_dag_tip,
                    state_root_digest: inventory.state_root_digest,
                    observed_at_unix: inventory.observed_at_unix,
                    received_at_unix: now,
                    inventory_generation: inventory.inventory_generation,
                    age_secs: now.saturating_sub(inventory.observed_at_unix),
                    direct_request_capable: connection_generation > 0,
                    connected: connection_generation > 0,
                },
            },
        );
        state.remote_tip_inventory_accepted_total =
            state.remote_tip_inventory_accepted_total.saturating_add(1);
        true
    } else {
        *state
            .remote_tip_inventory_rejected_total
            .entry("not_fresher".to_string())
            .or_insert(0) += 1;
        false
    }
}

fn remote_tip_inventory_snapshot(state: &mut InnerState) -> Vec<RemoteSelectedTipStatus> {
    prune_remote_tip_inventory(state, now_unix());
    state
        .remote_selected_tip_inventory
        .values()
        .map(|entry| {
            let mut status = entry.status.clone();
            status.age_secs = now_unix().saturating_sub(status.observed_at_unix);
            status.received_at_unix = entry.last_seen_unix;
            status
        })
        .collect()
}

fn peer_jitter(peer: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    peer.hash(&mut hasher);
    hasher.finish() % 3
}

const FLAP_WINDOW: StdDuration = StdDuration::from_secs(45);
const FLAP_BASE_COOLDOWN: u64 = 30;
const PEER_SCORE_MIN: i32 = -200;
const PEER_SCORE_MAX: i32 = 200;
const PEER_SUCCESS_BASE_BONUS: i32 = 8;
const PEER_FAILURE_BASE_PENALTY: i32 = 12;
const PEER_FAILURE_STREAK_PENALTY: i32 = 4;
const PEER_FAILURE_RECENT_PENALTY: i32 = 2;
const BACKOFF_BASE_SECS: u64 = 2;
const BACKOFF_EXP_CAP: u32 = 8;
const BACKOFF_MAX_SECS: u64 = 300;
const MESSAGE_DEDUP_WINDOW_SECS: u64 = 120;
const MAX_INV_BLOCK_HASHES: usize = 512;
const MAX_INV_BLOCK_REQUEST_FANOUT: usize = 64;
const TX_INBOUND_DEDUP_WINDOW_SECS: u64 = 120;
const TX_OUTBOUND_DEDUP_WINDOW_SECS: u64 = 30;
const MAX_TX_MESSAGE_BYTES: usize = 64 * 1024;
const TX_INBOUND_RATE_WINDOW_SECS: u64 = 1;
const TX_INBOUND_SOFT_MAX_PER_WINDOW: usize = 128;
const PEER_INBOUND_RATE_WINDOW_SECS: u64 = 1;
const PEER_MAX_INBOUND_MESSAGES_PER_WINDOW: usize = 192;
/// Network-wide cap on new (not recently seen) inbound blocks admitted per
/// window, summed over all peers. Covers gossip blocks and BlockData that does
/// not answer one of our own GetBlock requests (correlated peer-addressed, or
/// a generic request for that hash within GENERIC_GETBLOCK_REQUEST_TTL_SECS).
/// Per-peer limits multiply with the number of peers, and work and difficulty
/// are only validated by core, after the consumer takes the chain write lock;
/// this cap bounds how many such blocks reach the inbound queue.
///
/// Provisional local transport protection, not a consensus rule: it decides
/// only which messages this node queues now. The value is not measured. The
/// native v3 cadence target is 500 ms (2 blocks per second, plus DAG-parallel
/// blocks), and peers may rebroadcast up to 256 blocks per 8 s each; tune it
/// from `inbound_unique_block_budget_shed_total` under real load.
const INBOUND_UNIQUE_BLOCK_WINDOW_SECS: u64 = 1;
const INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW: usize = 64;
/// How long a hash sent in a generic (broadcast) GetBlock stays "requested",
/// so that a BlockData answering it bypasses the unique-block budget. Covers
/// pulsedagd's longest block-request backoff (120 s); a retry refreshes it.
const GENERIC_GETBLOCK_REQUEST_TTL_SECS: u64 = 120;
/// Cap on tracked generic GetBlock hashes: twice pulsedagd's limit of 512
/// pending block requests. Past it, new hashes are not tracked and their
/// responses fall back to the budget.
const MAX_TRACKED_GENERIC_GETBLOCK_REQUESTS: usize = 1024;
const PEER_DIAL_ATTEMPT_WINDOW_SECS: u64 = 60;
const PEER_MAX_DIAL_ATTEMPTS_PER_WINDOW: usize = 8;
const PEER_VALID_RELAY_BONUS: i32 = 2;
const PEER_MALFORMED_MESSAGE_PENALTY: i32 = 18;
const PEER_CHAIN_MISMATCH_PENALTY: i32 = 10;
const PEER_RATE_LIMIT_PENALTY: i32 = 8;
const PEER_INVALID_BLOCK_PENALTY: i32 = 24;
const PEER_INVALID_ANNOUNCEMENT_PENALTY: i32 = 12;
const PEER_INVALID_BLOCK_ANNOUNCE_COOLDOWN_THRESHOLD: u32 = 3;
const PEER_INVALID_BLOCK_ANNOUNCE_COOLDOWN_SECS: u64 = 90;
const BLOCK_OUTBOUND_DEDUP_WINDOW_SECS: u64 = 30;
const RECOVERY_REBROADCAST_GRACE_SECS: u64 = 8;
const RECOVERY_REBROADCAST_BUDGET_WINDOW_SECS: u64 = 8;
const RECOVERY_REBROADCAST_BUDGET_PER_WINDOW: usize = 256;
const MAX_DEDUP_TRACKED_IDS: usize = 16_384;
const BLOCK_PRIORITY_BURST_LIMIT: usize = 8;
const PRIORITY_TX_BURST_LIMIT: usize = 3;
const TX_PRIORITY_FEE_THRESHOLD: u64 = 1_000;
const TX_RELAY_BUDGET_WINDOW_SECS: u64 = 1;
const TX_RELAY_BUDGET_PER_WINDOW: usize = 256;
const TX_RELAY_BUDGET_OVERFLOW_SAMPLE_EVERY: u64 = 8;
const TX_BUDGET_LOAD_SHED_QUEUE_DEPTH_THRESHOLD: usize = 512;
const OUTBOUND_QUEUE_SOFT_CAP: usize = 1024;
const CONNECTION_SHAPING_DEGRADED_CAP_DIVISOR: usize = 3;
const CONNECTION_SHAPING_MIN_HEALTHY_SLOTS: usize = 1;
const CONNECTION_PRESSURE_DEGRADED_BPS_THRESHOLD: usize = 4_500;
const CONNECTION_PRESSURE_MIN_BUDGET_DIVISOR: usize = 2;
const CONNECTION_PRESSURE_RECOVERY_BOOST_BPS: usize = 2_500;
const TOPOLOGY_BUCKET_COUNT: usize = 8;
const TOPOLOGY_BUCKET_SOFT_CAP_DIVISOR: usize = 2;
const DEGRADED_MODE_DEGRADED_BPS_THRESHOLD: usize = 4_000;

fn peer_lifecycle_tier(health: &PeerHealth, now: u64) -> &'static str {
    if health.suppressed_until_unix > now || health.next_retry_unix > now {
        return "cooldown";
    }
    if health.connected && health.fail_streak == 0 && health.score >= 90 && health.flap_events == 0
    {
        return "healthy";
    }
    if health.fail_streak >= 3 || health.score < 60 {
        return "degraded";
    }
    if health.fail_streak > 0 || !health.recent_failures_unix.is_empty() || health.flap_events > 0 {
        return "recovering";
    }
    "watch"
}

fn peer_recovery_tier(health: &PeerHealth, now: u64) -> &'static str {
    if health.suppressed_until_unix > now {
        "quarantine"
    } else if health.next_retry_unix > now || health.fail_streak >= 2 {
        "assisted"
    } else if peer_lifecycle_tier(health, now) == "recovering" {
        "recovering"
    } else {
        "steady"
    }
}

fn peer_recovery_reason(health: &PeerHealth, now: u64) -> Option<String> {
    if let Some(error) = health
        .last_error
        .as_ref()
        .filter(|error| !error.trim().is_empty())
    {
        return Some(format!("last_error: {error}"));
    }
    if health.suppressed_until_unix > now {
        return Some(format!(
            "flap guard active until {}",
            health.suppressed_until_unix
        ));
    }
    if health.next_retry_unix > now {
        return Some(format!("retry cooldown until {}", health.next_retry_unix));
    }
    if !health.connected {
        return Some("peer is disconnected".to_string());
    }
    if health.fail_streak > 0 {
        return Some(format!("{} consecutive failure(s)", health.fail_streak));
    }
    if health.flap_events > 0 {
        return Some(format!(
            "{} flap event(s) in recovery window",
            health.flap_events
        ));
    }
    if !health.recent_failures_unix.is_empty() {
        return Some(format!(
            "{} recent failure(s) still in recovery window",
            health.recent_failures_unix.len()
        ));
    }
    if health.score < 90 {
        return Some(format!(
            "peer score below healthy threshold: {}",
            health.score
        ));
    }
    None
}

fn peer_score_components(health: &PeerHealth, now: u64) -> PeerScoreComponents {
    let recent_block_bonus = health
        .last_successful_block_unix
        .and_then(|last| now.checked_sub(last))
        .map(|age| 36i64.saturating_sub(age as i64 / 2).max(0))
        .unwrap_or(0);
    let recent_rate_limit_penalty = health
        .last_rate_limited_unix
        .and_then(|last| now.checked_sub(last))
        .map(|age| 48i64.saturating_sub(age as i64).max(0))
        .unwrap_or(0);
    let connection_age_bonus = health
        .last_successful_connect_unix
        .and_then(|last| now.checked_sub(last))
        .map(|age| ((age / 30) as i64).min(24))
        .unwrap_or(0);
    let failure_penalty = (health.fail_streak as i64).min(8) * 32
        + (health.recent_failures_unix.len() as i64).min(8) * 12;
    let bounded_score = (health.score as i64 + recent_block_bonus + connection_age_bonus
        - recent_rate_limit_penalty
        - failure_penalty)
        .clamp(PEER_SCORE_MIN as i64, PEER_SCORE_MAX as i64);
    PeerScoreComponents {
        base_score: health.score,
        recent_block_bonus,
        recent_rate_limit_penalty,
        connection_age_bonus,
        failure_penalty,
        bounded_score,
    }
}

fn peer_rate_limited_recently(health: &PeerHealth, now: u64) -> bool {
    health.last_rate_limited_unix.is_some_and(|last| {
        now.saturating_sub(last) <= PEER_INBOUND_RATE_WINDOW_SECS.saturating_mul(4)
    })
}

fn peer_eligible_for_sync(peer_id: &str, health: &PeerHealth, active: bool, _now: u64) -> bool {
    active && health.connected && health.chain_id_compatible && is_valid_peer_id(peer_id)
}

fn peer_health_states(peer_id: &str, health: &PeerHealth, active: bool, now: u64) -> Vec<String> {
    let mut states = Vec::new();
    if active && health.connected {
        states.push("connected".to_string());
    }
    if active {
        states.push("active".to_string());
    }
    if peer_lifecycle_tier(health, now) == "recovering" {
        states.push("recovering".to_string());
    }
    if health.next_retry_unix > now || health.suppressed_until_unix > now {
        states.push("cooling_down".to_string());
    }
    if peer_rate_limited_recently(health, now) {
        states.push("rate_limited".to_string());
    }
    if peer_eligible_for_sync(peer_id, health, active, now) {
        states.push("eligible_for_sync".to_string());
    }
    states
}

type PeerRecoverySnapshot = (
    usize,
    usize,
    usize,
    usize,
    usize,
    usize,
    usize,
    usize,
    usize,
    usize,
    usize,
    usize,
    String,
    Vec<PeerRecoveryStatus>,
);

fn peer_recovery_snapshot(state: &InnerState) -> PeerRecoverySnapshot {
    let now = now_unix();
    let mut peer_recovery = state
        .peer_book
        .iter()
        .map(|(peer_id, health)| {
            let direct_active = state.active_connections.get(peer_id).copied().unwrap_or(0) > 0;
            let transport_active = if mode_connected_peers_are_real_network(&state.mode) {
                direct_active
            } else {
                health.connected
            };
            let eligible_for_sync = peer_eligible_for_sync(peer_id, health, transport_active, now);
            PeerRecoveryStatus {
                peer_id: peer_id.clone(),
                chain_id: health.remote_chain_id.clone(),
                chain_id_compatible: health.chain_id_compatible,
                last_activity_unix: health
                    .last_seen_unix
                    .or(health.last_successful_connect_unix)
                    .or(health.last_failure_unix)
                    .or(health.last_recovery_unix),
                score: health.score,
                fail_streak: health.fail_streak,
                lifecycle_tier: peer_lifecycle_tier(health, now).to_string(),
                recovery_tier: peer_recovery_tier(health, now).to_string(),
                recovery_reason: peer_recovery_reason(health, now),
                connected: transport_active && health.connected,
                last_seen_unix: health.last_seen_unix,
                last_successful_connect_unix: health.last_successful_connect_unix,
                next_retry_unix: health.next_retry_unix,
                reconnect_attempts: health.reconnect_attempts,
                recovery_success_count: health.recovery_success_count,
                last_recovery_unix: health.last_recovery_unix,
                recent_failures_unix: health.recent_failures_unix.clone(),
                cooldown_suppressed_count: health.cooldown_suppressed_count,
                flap_suppressed_count: health.flap_suppressed_count,
                flap_events: health.flap_events,
                suppression_until_unix: (health.suppressed_until_unix > now)
                    .then_some(health.suppressed_until_unix),
                last_error: health.last_error.clone(),
                last_error_unix: health.last_error_unix,
                last_error_source: health.last_error_source.clone(),
                health_states: peer_health_states(peer_id, health, transport_active, now),
                eligible_for_sync,
                last_successful_block_unix: health.last_successful_block_unix,
                last_rate_limited_unix: health.last_rate_limited_unix,
                connection_age_secs: health
                    .last_successful_connect_unix
                    .map(|connected_at| now.saturating_sub(connected_at)),
                score_components: peer_score_components(health, now),
            }
        })
        .collect::<Vec<_>>();
    peer_recovery.sort_by(|a, b| a.peer_id.cmp(&b.peer_id));
    let peers_under_cooldown = peer_recovery
        .iter()
        .filter(|peer| peer.next_retry_unix > now)
        .count();
    let peers_under_flap_guard = peer_recovery
        .iter()
        .filter(|peer| peer.suppression_until_unix.is_some())
        .count();
    let peer_lifecycle_healthy = peer_recovery
        .iter()
        .filter(|peer| peer.lifecycle_tier == "healthy")
        .count();
    let peer_lifecycle_watch = peer_recovery
        .iter()
        .filter(|peer| peer.lifecycle_tier == "watch")
        .count();
    let peer_lifecycle_degraded = peer_recovery
        .iter()
        .filter(|peer| peer.lifecycle_tier == "degraded")
        .count();
    let peer_lifecycle_cooldown = peer_recovery
        .iter()
        .filter(|peer| peer.lifecycle_tier == "cooldown")
        .count();
    let peer_lifecycle_recovering = peer_recovery
        .iter()
        .filter(|peer| peer.lifecycle_tier == "recovering")
        .count();
    let peer_retention_active_total = peer_recovery
        .iter()
        .filter(|peer| peer.health_states.iter().any(|state| state == "active"))
        .count();
    let peer_retention_recovering_total = peer_lifecycle_recovering;
    let peer_retention_cooldown_total = peer_lifecycle_cooldown;
    let peer_sync_eligible_total = peer_recovery
        .iter()
        .filter(|peer| peer.eligible_for_sync)
        .count();
    let peer_sync_suppressed_total = peer_recovery
        .iter()
        .filter(|peer| !peer.eligible_for_sync)
        .filter(|peer| {
            peer.connected
                || peer
                    .health_states
                    .iter()
                    .any(|state| state == "cooling_down")
        })
        .count();
    let degraded_mode = if peer_recovery.is_empty() {
        "unknown"
    } else {
        let degraded_like =
            peer_lifecycle_degraded + peer_lifecycle_cooldown + peer_lifecycle_recovering;
        if degraded_like.saturating_mul(10_000)
            >= peer_recovery.len() * DEGRADED_MODE_DEGRADED_BPS_THRESHOLD
        {
            "explicit-degraded"
        } else {
            "normal"
        }
    };
    (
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
        degraded_mode.to_string(),
        peer_recovery,
    )
}

fn peer_final_state_snapshots(
    state: &InnerState,
) -> (Vec<PeerConnectionFinalState>, Vec<PeerConnectionFinalState>) {
    let mut inbound = Vec::new();
    let mut outbound = Vec::new();
    for final_state in state.peer_connection_final_state.values() {
        match final_state.direction.as_str() {
            "inbound" => inbound.push(final_state.clone()),
            "outbound" => outbound.push(final_state.clone()),
            _ => {}
        }
    }
    inbound.sort_by(|a, b| a.peer_id.cmp(&b.peer_id));
    outbound.sort_by(|a, b| a.peer_id.cmp(&b.peer_id));
    (inbound, outbound)
}

fn record_peer_lifecycle_event(state: &mut InnerState, event: &str) {
    *state
        .peer_lifecycle_event_counters
        .entry(event.to_string())
        .or_insert(0) += 1;
}

fn record_peer_error(state: &mut InnerState, peer: &str, source: &str, error: String, now: u64) {
    state
        .last_error_by_peer
        .insert(peer.to_string(), error.clone());
    let health = state.peer_book.entry(peer.to_string()).or_default();
    health.last_error = Some(error);
    health.last_error_unix = Some(now);
    health.last_error_source = Some(source.to_string());
}

fn connection_direction_from_endpoint_debug(endpoint: &str) -> &'static str {
    if endpoint.contains("Dialer") {
        "outbound"
    } else if endpoint.contains("Listener") {
        "inbound"
    } else {
        "unknown"
    }
}

fn sync_candidates_snapshot(state: &InnerState) -> Vec<RankedSyncPeer> {
    let now = now_unix();
    let candidates = state
        .peer_book
        .iter()
        .filter(|(peer_id, _)| is_valid_peer_id(peer_id))
        .map(|(peer_id, health)| SyncPeerCandidate {
            peer_id: peer_id.clone(),
            score: health.score,
            fail_streak: health.fail_streak,
            connected: health.connected
                && (!mode_connected_peers_are_real_network(&state.mode)
                    || state.active_connections.get(peer_id).copied().unwrap_or(0) > 0),
            next_retry_unix: health.next_retry_unix,
            suppressed_until_unix: health.suppressed_until_unix,
            recovery_success_count: health.recovery_success_count,
            recent_failures: health.recent_failures_unix.len(),
            last_successful_block_unix: health.last_successful_block_unix,
            last_rate_limited_unix: health.last_rate_limited_unix,
            last_successful_connect_unix: health.last_successful_connect_unix,
        })
        .collect::<Vec<_>>();
    rank_sync_candidates(&candidates, now)
}

fn is_valid_peer_id(peer_id: &str) -> bool {
    if peer_id.trim().is_empty() {
        return false;
    }
    if peer_id.contains("/p2p/")
        || peer_id.contains("/ip4/")
        || peer_id.contains("/ip6/")
        || peer_id.contains("/tcp/")
        || peer_id.contains("/udp/")
    {
        return false;
    }
    // Reject full multiaddr strings while allowing stable test/local synthetic IDs.
    peer_id.parse::<Multiaddr>().is_err()
}

fn topology_bucket_for_peer(peer_id: &str) -> usize {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    peer_id.hash(&mut hasher);
    (hasher.finish() as usize) % TOPOLOGY_BUCKET_COUNT.max(1)
}

fn topology_stats_for_connected_peers(peers: &[String]) -> (usize, usize, u16, u16) {
    if peers.is_empty() {
        return (TOPOLOGY_BUCKET_COUNT, 0, 0, 0);
    }
    let mut counts: HashMap<usize, usize> = HashMap::new();
    for peer in peers {
        *counts.entry(topology_bucket_for_peer(peer)).or_insert(0) += 1;
    }
    let total = peers.len().max(1);
    let dominant = counts.values().copied().max().unwrap_or(0);
    let distinct = counts.len();
    let dominant_share_bps = ((dominant * 10_000) / total).min(10_000) as u16;
    let bucket_coverage_bps = ((distinct * 10_000) / TOPOLOGY_BUCKET_COUNT.max(1)).min(10_000);
    let dominance_penalty_bps = 10_000usize.saturating_sub(dominant_share_bps as usize);
    let diversity_score_bps = ((bucket_coverage_bps + dominance_penalty_bps) / 2).min(10_000);
    (
        TOPOLOGY_BUCKET_COUNT,
        distinct,
        dominant_share_bps,
        diversity_score_bps as u16,
    )
}

fn connectivity_accounting_diagnostics(
    state: &mut InnerState,
) -> (Vec<String>, usize, bool, usize) {
    let mut diagnostics = Vec::new();
    let connected = state
        .connected_peers
        .iter()
        .cloned()
        .collect::<HashSet<_>>();
    let inbound_unaccounted = state
        .peer_connection_final_state
        .values()
        .filter(|final_state| {
            final_state.direction == "inbound"
                && final_state.state == "connected"
                && final_state.active_connections > 0
                && !connected.contains(&final_state.peer_id)
        })
        .count();
    if inbound_unaccounted > 0 {
        state.bootnode_inbound_not_promoted_total = state
            .bootnode_inbound_not_promoted_total
            .saturating_add(inbound_unaccounted as u64);
        diagnostics.push(format!(
            "inbound_connection_accepted_but_not_counted:{inbound_unaccounted}"
        ));
        diagnostics.push(format!(
            "bootnode_inbound_not_promoted_total:{inbound_unaccounted}"
        ));
    }
    let active_total = state.active_connections.values().copied().sum::<usize>();
    if state.connected_peers.is_empty() && active_total > 0 {
        state.private_topology_asymmetric_peer_count_total = state
            .private_topology_asymmetric_peer_count_total
            .saturating_add(1);
        state.peer_reports_connected_to_bootnode_but_bootnode_reports_zero_total = state
            .peer_reports_connected_to_bootnode_but_bootnode_reports_zero_total
            .saturating_add(1);
        diagnostics.push(format!(
            "peer_reports_connected_to_us_but_local_zero_peers:active_connections={active_total}"
        ));
        diagnostics.push("private_topology_asymmetric_peer_count_total".to_string());
        diagnostics
            .push("peer_reports_connected_to_bootnode_but_bootnode_reports_zero_total".to_string());
    }
    let bootnode_root_zero_private_topology = state.bootnodes_configured.is_empty()
        && state.connected_peers.is_empty()
        && mode_connected_peers_are_real_network(&state.mode)
        && !state.listening.is_empty();
    if bootnode_root_zero_private_topology {
        diagnostics.push("bootnode_root_no_inbound_peers_counted".to_string());
        diagnostics.push(format!(
            "private_topology_below_min_connected_peers:connected=0,min={}",
            private_rehearsal_min_useful_peer_target(state)
        ));
    }
    let bootnode_mismatch = state.connected_peers.is_empty()
        && (active_total > 0 || !state.bootstrap_connected_peer_ids.is_empty())
        && (!state.bootnodes_configured.is_empty() || bootnode_root_zero_private_topology);
    if bootnode_mismatch {
        diagnostics.push("bootnode_peer_accounting_mismatch".to_string());
    }
    let bootnode_inbound_peers_counted = state
        .peer_connection_final_state
        .values()
        .filter(|final_state| {
            final_state.direction == "inbound"
                && final_state.state == "connected"
                && final_state.active_connections > 0
                && connected.contains(&final_state.peer_id)
        })
        .count();
    if bootnode_inbound_peers_counted > 0 {
        diagnostics.push(format!(
            "bootnode_inbound_peers_counted:{bootnode_inbound_peers_counted}"
        ));
    }
    (
        diagnostics,
        inbound_unaccounted,
        bootnode_mismatch,
        bootnode_inbound_peers_counted,
    )
}

fn refresh_connected_peers_from_health(state: &mut InnerState) {
    if mode_connected_peers_are_real_network(&state.mode) {
        let mut active = state
            .active_connections
            .iter()
            .filter_map(|(peer_id, connections)| {
                (*connections > 0 && is_valid_peer_id(peer_id)).then_some(peer_id.clone())
            })
            .collect::<Vec<_>>();
        active.sort();
        let active_set = active.iter().cloned().collect::<HashSet<_>>();
        let has_active_connections = !active_set.is_empty();
        let budget = adaptive_connection_slot_budget(state, now_unix());
        let now = now_unix();
        let mut active_peer_ids = state
            .active_connections
            .iter()
            .filter_map(|(peer_id, connections)| (*connections > 0).then_some(peer_id.clone()))
            .collect::<HashSet<_>>();
        let mut eligible = Vec::new();
        for peer in sync_candidates_snapshot(state) {
            let is_eligible = state
                .peer_book
                .get(&peer.peer_id)
                .map(|health| {
                    active_peer_ids.contains(&peer.peer_id)
                        && health.connected
                        && health.chain_id_compatible
                        && (peer.excluded_until_unix.is_none()
                            || active_peer_ids.contains(&peer.peer_id))
                })
                .unwrap_or(false);
            if is_eligible {
                active_peer_ids.remove(&peer.peer_id);
                eligible.push(peer.peer_id);
            }
        }
        let mut active_remainder = active_peer_ids
            .into_iter()
            .filter(|peer_id| {
                state
                    .peer_book
                    .get(peer_id)
                    .map(|health| health.chain_id_compatible)
                    .unwrap_or(true)
            })
            .collect::<Vec<_>>();
        active_remainder.sort();
        eligible.extend(active_remainder);
        let mut healthy = Vec::new();
        let mut recovering = Vec::new();
        let mut watch = Vec::new();
        let mut degraded = Vec::new();
        for peer_id in eligible {
            let tier = state
                .peer_book
                .get(&peer_id)
                .map(|health| peer_lifecycle_tier(health, now))
                .unwrap_or("degraded");
            match tier {
                "healthy" => healthy.push(peer_id),
                "recovering" => recovering.push(peer_id),
                "watch" => watch.push(peer_id),
                _ => degraded.push(peer_id),
            }
        }
        let mut shaped = Vec::new();
        let min_healthy_slots = CONNECTION_SHAPING_MIN_HEALTHY_SLOTS.min(budget);
        shaped.extend(healthy.iter().take(min_healthy_slots).cloned());
        shaped.extend(healthy.iter().skip(min_healthy_slots).cloned());
        shaped.extend(recovering);
        shaped.extend(watch);
        let remaining = budget.saturating_sub(shaped.len());
        if remaining > 0 {
            let degraded_cap = if !healthy.is_empty() {
                budget.max(1) / CONNECTION_SHAPING_DEGRADED_CAP_DIVISOR.max(1)
            } else {
                remaining
            }
            .max(1);
            shaped.extend(degraded.into_iter().take(remaining.min(degraded_cap)));
        }
        let topology_soft_cap = std::cmp::max(1, budget.div_ceil(TOPOLOGY_BUCKET_SOFT_CAP_DIVISOR));
        let mut bucket_counts: HashMap<usize, usize> = HashMap::new();
        let mut selected = Vec::with_capacity(if has_active_connections {
            active.len()
        } else {
            std::cmp::min(shaped.len(), budget)
        });
        let mut deferred = Vec::new();
        for peer_id in shaped {
            if !has_active_connections && selected.len() >= budget {
                break;
            }
            let bucket = topology_bucket_for_peer(&peer_id);
            if bucket_counts.get(&bucket).copied().unwrap_or(0) < topology_soft_cap {
                *bucket_counts.entry(bucket).or_insert(0) += 1;
                selected.push(peer_id);
            } else {
                deferred.push(peer_id);
            }
        }
        for peer_id in deferred {
            if !has_active_connections && selected.len() >= budget {
                break;
            }
            selected.push(peer_id);
        }
        if has_active_connections {
            for peer_id in active {
                let useful = state
                    .peer_book
                    .get(&peer_id)
                    .map(|health| health.chain_id_compatible)
                    .unwrap_or(true);
                if useful
                    && !selected
                        .iter()
                        .any(|selected_peer| selected_peer == &peer_id)
                {
                    selected.push(peer_id);
                }
            }
        }
        state.connected_peers = selected;
    } else {
        state.connected_peers.clear();
    }
}

fn adaptive_connection_slot_budget(state: &InnerState, now: u64) -> usize {
    if state.connection_slot_budget == 0 {
        return usize::MAX;
    }
    let total = state
        .peer_book
        .values()
        .filter(|health| health.connected)
        .count();
    if total == 0 {
        return state.connection_slot_budget;
    }
    let degraded = state
        .peer_book
        .values()
        .filter(|health| health.connected)
        .filter(|health| matches!(peer_lifecycle_tier(health, now), "degraded" | "cooldown"))
        .count();
    let recovery = state
        .peer_book
        .values()
        .filter(|health| health.connected)
        .filter(|health| peer_lifecycle_tier(health, now) == "recovering")
        .count();
    let degraded_share_bps = (degraded * 10_000) / total.max(1);
    let mut budget = state.connection_slot_budget;
    if degraded_share_bps >= CONNECTION_PRESSURE_DEGRADED_BPS_THRESHOLD {
        let min_budget = std::cmp::max(
            CONNECTION_SHAPING_MIN_HEALTHY_SLOTS,
            state.connection_slot_budget / CONNECTION_PRESSURE_MIN_BUDGET_DIVISOR.max(1),
        );
        budget = budget.max(1).saturating_sub(1).max(min_budget);
    }
    if recovery > 0 {
        let boost = ((state.connection_slot_budget * CONNECTION_PRESSURE_RECOVERY_BOOST_BPS)
            / 10_000)
            .max(1);
        budget = budget
            .saturating_add(boost.min(recovery))
            .min(state.connection_slot_budget);
    }
    budget.max(1)
}

fn update_selected_sync_peer(
    state: &mut InnerState,
    sync_candidates: &[RankedSyncPeer],
    now: u64,
) -> Option<String> {
    const SYNC_SELECTION_SWITCH_MARGIN: i64 = 20;
    const SYNC_SELECTION_MIN_HOLD_SECS: u64 = 12;

    let rank_score_for = |peer_id: &str| -> i64 {
        sync_candidates
            .iter()
            .find(|peer| peer.peer_id == peer_id)
            .map(|peer| peer.rank_score)
            .unwrap_or(i64::MIN / 2)
    };
    let direct_transport_required = mode_connected_peers_are_real_network(&state.mode);
    let progress_for = |peer_id: &str| -> Option<(u64, u64, u64)> {
        let entry = state.remote_selected_tip_inventory.get(peer_id)?;
        let direct_connection = state.active_connections.get(peer_id).copied().unwrap_or(0) > 0;
        if entry.status.chain_id != state.chain_id
            || now.saturating_sub(entry.last_seen_unix) > TIP_INVENTORY_TTL_SECS
            || !direct_connection
            || entry.status.selected_tip.is_none()
        {
            return None;
        }
        Some((
            entry.status.selected_height,
            entry.status.selected_blue_score.unwrap_or(0),
            entry.status.inventory_generation,
        ))
    };
    let preferred = sync_candidates
        .iter()
        .filter(|candidate| is_valid_peer_id(&candidate.peer_id))
        .filter(|candidate| candidate.excluded_until_unix.is_none())
        .filter(|candidate| {
            !direct_transport_required || state.connected_peers.contains(&candidate.peer_id)
        })
        .max_by(|a, b| {
            a.rank_score
                .cmp(&b.rank_score)
                .then_with(|| progress_for(&a.peer_id).cmp(&progress_for(&b.peer_id)))
                .then_with(|| b.peer_id.cmp(&a.peer_id))
        })
        .map(|candidate| candidate.peer_id.clone())
        .or_else(|| {
            state
                .connected_peers
                .iter()
                .filter(|peer_id| is_valid_peer_id(peer_id))
                .min()
                .cloned()
        });
    let preferred_rank_score = preferred
        .as_deref()
        .map(rank_score_for)
        .unwrap_or(i64::MIN / 2);
    let current_is_eligible = state
        .selected_sync_peer
        .as_ref()
        .map(|peer| {
            state.connected_peers.contains(peer)
                || (!direct_transport_required
                    && sync_candidates.iter().any(|candidate| {
                        candidate.peer_id == *peer && candidate.excluded_until_unix.is_none()
                    }))
        })
        .unwrap_or(false);
    let sticky_active = state.sync_selection_sticky_until_unix > now;

    if sticky_active && current_is_eligible {
        return state.selected_sync_peer.clone();
    }

    if let (Some(current_peer), Some(next_peer)) =
        (state.selected_sync_peer.as_deref(), preferred.as_deref())
    {
        if current_peer != next_peer && current_is_eligible {
            let current_rank_score = rank_score_for(current_peer);
            let switch_delta = preferred_rank_score.saturating_sub(current_rank_score);
            let equal_health_progress_advance = preferred_rank_score == current_rank_score
                && progress_for(next_peer) > progress_for(current_peer);
            if switch_delta < SYNC_SELECTION_SWITCH_MARGIN && !equal_health_progress_advance {
                state.sync_selection_sticky_until_unix = now.saturating_add(
                    state
                        .sync_selection_stickiness_secs
                        .max(SYNC_SELECTION_MIN_HOLD_SECS),
                );
                return state.selected_sync_peer.clone();
            }
        }
    }

    if let Some(next_peer) = preferred {
        let changed = state.selected_sync_peer.as_deref() != Some(next_peer.as_str());
        if changed {
            state.selected_sync_peer = Some(next_peer.clone());
        }
        if state.sync_selection_stickiness_secs > 0 {
            state.sync_selection_sticky_until_unix =
                now.saturating_add(state.sync_selection_stickiness_secs);
        }
        return Some(next_peer);
    }

    state.selected_sync_peer = None;
    state.sync_selection_sticky_until_unix = 0;
    None
}

#[derive(Default)]
struct OutboundPriorityQueue {
    blocks: std::collections::VecDeque<OutboundMessage>,
    priority_txs: std::collections::VecDeque<OutboundMessage>,
    standard_txs: std::collections::VecDeque<OutboundMessage>,
    consecutive_block_picks: usize,
    consecutive_priority_tx_picks: usize,
    tx_recovery_credit: usize,
}

fn track_queue_depth_on_enqueue(state: &mut InnerState) {
    state.queue_max_depth = state.queue_max_depth.max(state.queued_messages);
}

#[derive(Debug)]
struct PreparedBlockPublishV1 {
    bytes: Vec<u8>,
    topic_name: String,
    message_kind: &'static str,
    message_id: String,
}

#[derive(Debug)]
enum PreparedAutomaticBlockRelayV1 {
    Compact(Vec<PreparedBlockPublishV1>),
    Full(PreparedBlockPublishV1),
}

fn prepare_full_block_publish_v1(
    chain_id: &str,
    block: &Block,
) -> Result<PreparedBlockPublishV1, serde_json::Error> {
    Ok(PreparedBlockPublishV1 {
        bytes: serde_json::to_vec(&NetworkMessage::NewBlock {
            chain_id: chain_id.to_string(),
            block: block.clone(),
        })?,
        topic_name: format!("{chain_id}-blocks"),
        message_kind: "block",
        message_id: message_id_for_block(block),
    })
}

fn plan_automatic_compact_block_relay_v1(
    state: &InnerState,
    block: &Block,
) -> Option<(Vec<String>, CompactRelayWireV1)> {
    if state.mode != P2P_MODE_LIBP2P_REAL {
        return None;
    }

    let mut peer_ids = state.connected_peers.clone();
    peer_ids.sort();
    peer_ids.dedup();
    if peer_ids.is_empty() {
        return None;
    }

    let announcement =
        build_compact_block_announcement_for_chain_v1(block, &state.chain_id).ok()?;
    let wire = CompactRelayWireV1::Announce(announcement);
    if peer_ids
        .iter()
        .any(|peer_id| validate_compact_relay_send(state, peer_id, &wire).is_err())
    {
        return None;
    }

    Some((peer_ids, wire))
}

fn prepare_automatic_compact_block_relay_v1(
    inner: &Arc<Mutex<InnerState>>,
    chain_id: &str,
    peer_ids: &[String],
    wire: &CompactRelayWireV1,
    fallback_block: &Block,
) -> Result<PreparedAutomaticBlockRelayV1, serde_json::Error> {
    if peer_ids.is_empty() {
        return prepare_full_block_publish_v1(chain_id, fallback_block)
            .map(PreparedAutomaticBlockRelayV1::Full);
    }

    let preflight_ok = {
        let guard = inner
            .lock()
            .map_err(|_| <serde_json::Error as serde::ser::Error>::custom("p2p lock poisoned"))?;
        let mut connected_peer_ids = guard.connected_peers.clone();
        connected_peer_ids.sort();
        connected_peer_ids.dedup();
        guard.mode == P2P_MODE_LIBP2P_REAL
            && connected_peer_ids == peer_ids
            && peer_ids
                .iter()
                .all(|peer_id| validate_compact_relay_send(&guard, peer_id, wire).is_ok())
    };
    if !preflight_ok {
        return prepare_full_block_publish_v1(chain_id, fallback_block)
            .map(PreparedAutomaticBlockRelayV1::Full);
    }

    let mut prepared = Vec::with_capacity(peer_ids.len());
    for peer_id in peer_ids {
        let bytes = match encode_compact_relay_for_transport(inner, chain_id, peer_id, wire) {
            Ok(bytes) => bytes,
            Err(_) => {
                return prepare_full_block_publish_v1(chain_id, fallback_block)
                    .map(PreparedAutomaticBlockRelayV1::Full);
            }
        };
        prepared.push(PreparedBlockPublishV1 {
            bytes,
            topic_name: format!("{chain_id}-sync"),
            message_kind: "compact-relay-v1",
            message_id: format!(
                "sync:compact-relay-v1:{peer_id}:{}:{}",
                wire.kind(),
                serde_json::to_string(wire).unwrap_or_else(|_| wire.kind().to_string())
            ),
        });
    }

    Ok(PreparedAutomaticBlockRelayV1::Compact(prepared))
}

fn record_prepared_block_publish_v1(
    inner: &Arc<Mutex<InnerState>>,
    prepared: &PreparedBlockPublishV1,
) {
    note_swarm_event(inner, format!("publish-attempt:{}", prepared.topic_name));
    record_publish(
        inner,
        &prepared.topic_name,
        prepared.message_kind,
        &prepared.message_id,
    );
}

fn queue_backpressure_reject(state: &mut InnerState, reason: &str) -> bool {
    if state.queued_messages >= OUTBOUND_QUEUE_SOFT_CAP {
        state.queue_backpressure_drops = state.queue_backpressure_drops.saturating_add(1);
        note_drop_reason(state, reason.to_string());
        return true;
    }
    false
}

fn enqueue_outbound_message(
    _inner: &Arc<Mutex<InnerState>>,
    queue: &mut OutboundPriorityQueue,
    msg: OutboundMessage,
) {
    match msg {
        OutboundMessage::Block(block) => {
            queue.blocks.push_back(OutboundMessage::Block(block));
        }
        OutboundMessage::CompactRelayBlockBatch {
            peer_ids,
            wire,
            fallback_block,
        } => {
            queue
                .blocks
                .push_back(OutboundMessage::CompactRelayBlockBatch {
                    peer_ids,
                    wire,
                    fallback_block,
                });
        }
        OutboundMessage::CompactRelayReconstructedBlock { peer_id, block } => {
            queue
                .blocks
                .push_back(OutboundMessage::CompactRelayReconstructedBlock { peer_id, block });
        }
        OutboundMessage::InvBlock(hashes) => {
            queue.blocks.push_back(OutboundMessage::InvBlock(hashes));
        }
        OutboundMessage::GetHeaders {
            locator,
            stop_hash,
            limit,
        } => {
            queue.blocks.push_back(OutboundMessage::GetHeaders {
                locator,
                stop_hash,
                limit,
            });
        }
        OutboundMessage::GetHeadersFrom {
            peer_id,
            request_id,
            locator,
            stop_hash,
            limit,
        } => {
            queue.blocks.push_back(OutboundMessage::GetHeadersFrom {
                peer_id,
                request_id,
                locator,
                stop_hash,
                limit,
            });
        }
        OutboundMessage::Headers(headers) => {
            queue.blocks.push_back(OutboundMessage::Headers(headers));
        }
        OutboundMessage::HeadersTo {
            peer_id,
            request_id,
            headers,
        } => {
            queue.blocks.push_back(OutboundMessage::HeadersTo {
                peer_id,
                request_id,
                headers,
            });
        }
        OutboundMessage::GetBlockHeaders(hashes) => {
            queue
                .blocks
                .push_back(OutboundMessage::GetBlockHeaders(hashes));
        }
        OutboundMessage::BlockHeaders(headers) => {
            queue
                .blocks
                .push_back(OutboundMessage::BlockHeaders(headers));
        }
        OutboundMessage::GetBlock(hash) => {
            queue.blocks.push_back(OutboundMessage::GetBlock(hash));
        }
        OutboundMessage::DirectGetBlockAcceptedSnapshot { ticket, snapshot } => {
            queue
                .blocks
                .push_back(OutboundMessage::DirectGetBlockAcceptedSnapshot { ticket, snapshot });
        }
        OutboundMessage::GetBlockFrom {
            peer_id,
            hash,
            request_id,
        } => {
            queue.blocks.push_back(OutboundMessage::GetBlockFrom {
                peer_id,
                hash,
                request_id,
            });
        }
        OutboundMessage::BlockData {
            block,
            request_id,
            request_hash,
        } => {
            queue.blocks.push_back(OutboundMessage::BlockData {
                block,
                request_id,
                request_hash,
            });
        }
        OutboundMessage::GetTips => {
            queue.standard_txs.push_back(OutboundMessage::GetTips);
        }
        OutboundMessage::Tips(tips) => {
            queue.standard_txs.push_back(OutboundMessage::Tips(tips));
        }
        OutboundMessage::ProtocolSync { peer_id, wire } => {
            queue
                .standard_txs
                .push_back(OutboundMessage::ProtocolSync { peer_id, wire });
        }
        OutboundMessage::FastSync { peer_id, wire } => {
            queue
                .standard_txs
                .push_back(OutboundMessage::FastSync { peer_id, wire });
        }
        OutboundMessage::CompactRelay { peer_id, wire } => {
            queue
                .standard_txs
                .push_back(OutboundMessage::CompactRelay { peer_id, wire });
        }
        OutboundMessage::Transaction(tx) => {
            if tx.fee >= TX_PRIORITY_FEE_THRESHOLD {
                queue
                    .priority_txs
                    .push_back(OutboundMessage::Transaction(tx));
            } else {
                queue
                    .standard_txs
                    .push_back(OutboundMessage::Transaction(tx));
            }
        }
    }
}

fn pop_outbound_message(
    inner: &Arc<Mutex<InnerState>>,
    queue: &mut OutboundPriorityQueue,
) -> Option<OutboundMessage> {
    let blocks_waiting = !queue.blocks.is_empty();
    let priority_waiting = !queue.priority_txs.is_empty();
    let standard_waiting = !queue.standard_txs.is_empty();
    if !blocks_waiting && !priority_waiting && !standard_waiting {
        return None;
    }
    let tx_waiting = priority_waiting || standard_waiting;
    let take_tx_for_fairness =
        blocks_waiting && tx_waiting && queue.consecutive_block_picks >= BLOCK_PRIORITY_BURST_LIMIT;
    let pick_priority_lane = priority_waiting
        && (!standard_waiting || queue.consecutive_priority_tx_picks < PRIORITY_TX_BURST_LIMIT);
    if blocks_waiting && tx_waiting && queue.consecutive_block_picks >= BLOCK_PRIORITY_BURST_LIMIT {
        queue.tx_recovery_credit = queue.tx_recovery_credit.saturating_add(2);
    }
    let force_tx_recovery = tx_waiting && queue.tx_recovery_credit > 0;
    let picked = if take_tx_for_fairness || force_tx_recovery {
        queue.consecutive_block_picks = 0;
        if pick_priority_lane {
            queue.consecutive_priority_tx_picks =
                queue.consecutive_priority_tx_picks.saturating_add(1);
            queue.priority_txs.pop_front()
        } else {
            queue.consecutive_priority_tx_picks = 0;
            queue.standard_txs.pop_front()
        }
    } else if blocks_waiting {
        queue.consecutive_block_picks = queue.consecutive_block_picks.saturating_add(1);
        queue.consecutive_priority_tx_picks = 0;
        queue.blocks.pop_front()
    } else if pick_priority_lane {
        queue.consecutive_block_picks = 0;
        queue.consecutive_priority_tx_picks = queue.consecutive_priority_tx_picks.saturating_add(1);
        queue.priority_txs.pop_front()
    } else {
        queue.consecutive_block_picks = 0;
        queue.consecutive_priority_tx_picks = 0;
        queue.standard_txs.pop_front()
    };
    if let Some(OutboundMessage::Transaction(_)) = picked.as_ref() {
        queue.tx_recovery_credit = queue.tx_recovery_credit.saturating_sub(1);
    }
    if let (Some(msg), Ok(mut guard)) = (picked.as_ref(), inner.lock()) {
        guard.queued_messages = guard.queued_messages.saturating_sub(1);
        match msg {
            OutboundMessage::Block(_)
            | OutboundMessage::CompactRelayBlockBatch { .. }
            | OutboundMessage::CompactRelayReconstructedBlock { .. }
            | OutboundMessage::InvBlock(_)
            | OutboundMessage::GetHeaders { .. }
            | OutboundMessage::GetHeadersFrom { .. }
            | OutboundMessage::Headers(_)
            | OutboundMessage::HeadersTo { .. }
            | OutboundMessage::GetBlockHeaders(_)
            | OutboundMessage::BlockHeaders(_)
            | OutboundMessage::GetBlock(_)
            | OutboundMessage::GetBlockFrom { .. }
            | OutboundMessage::DirectGetBlockAcceptedSnapshot { .. }
            | OutboundMessage::BlockData { .. } => {
                guard.queued_block_messages = guard.queued_block_messages.saturating_sub(1);
                guard.dequeued_block_messages = guard.dequeued_block_messages.saturating_add(1);
                guard.queue_block_priority_picks =
                    guard.queue_block_priority_picks.saturating_add(1);
            }
            OutboundMessage::Transaction(_)
            | OutboundMessage::GetTips
            | OutboundMessage::Tips(_)
            | OutboundMessage::ProtocolSync { .. }
            | OutboundMessage::FastSync { .. }
            | OutboundMessage::CompactRelay { .. } => {
                guard.queued_non_block_messages = guard.queued_non_block_messages.saturating_sub(1);
                guard.dequeued_non_block_messages =
                    guard.dequeued_non_block_messages.saturating_add(1);
                guard.queue_non_block_fair_picks =
                    guard.queue_non_block_fair_picks.saturating_add(1);
                if blocks_waiting || priority_waiting {
                    guard.queue_starvation_relief_picks =
                        guard.queue_starvation_relief_picks.saturating_add(1);
                }
                if pick_priority_lane {
                    guard.queue_priority_tx_lane_picks =
                        guard.queue_priority_tx_lane_picks.saturating_add(1);
                } else {
                    guard.queue_standard_tx_lane_picks =
                        guard.queue_standard_tx_lane_picks.saturating_add(1);
                }
            }
        }
    }
    picked
}

fn drain_outbound_rx_to_priority_queue(
    inner: &Arc<Mutex<InnerState>>,
    outbound_rx: &mut mpsc::UnboundedReceiver<OutboundMessage>,
    queue: &mut OutboundPriorityQueue,
) {
    while let Ok(msg) = outbound_rx.try_recv() {
        enqueue_outbound_message(inner, queue, msg);
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct PeerBookSnapshot {
    #[serde(default)]
    persisted_at_unix: u64,
    peer_book: HashMap<String, PeerHealth>,
}

const PEER_RECORD_MAX_AGE_SECS: u64 = 60 * 60 * 24 * 30;
const RECENT_FAILURES_KEEP: usize = 8;

fn peer_state_path() -> Option<PathBuf> {
    std::env::var("PULSEDAG_P2P_PEER_STATE_PATH")
        .ok()
        .map(PathBuf::from)
}

fn load_peer_book(path: &PathBuf) -> HashMap<String, PeerHealth> {
    let now = now_unix();
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<PeerBookSnapshot>(&bytes).ok())
        .map(|snapshot| sanitize_loaded_peer_book(snapshot.peer_book, now))
        .unwrap_or_default()
}

fn persist_peer_book(path: &PathBuf, peer_book: &HashMap<String, PeerHealth>) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let snapshot = PeerBookSnapshot {
        persisted_at_unix: now_unix(),
        peer_book: peer_book.clone(),
    };
    if let Ok(bytes) = serde_json::to_vec(&snapshot) {
        let _ = fs::write(path, bytes);
    }
}

fn sanitize_loaded_peer_book(
    peer_book: HashMap<String, PeerHealth>,
    now: u64,
) -> HashMap<String, PeerHealth> {
    let stale_before = now.saturating_sub(PEER_RECORD_MAX_AGE_SECS);
    peer_book
        .into_iter()
        .filter_map(|(peer, mut health)| {
            let last_activity = health
                .last_seen_unix
                .or(health.last_successful_connect_unix)
                .or(health.last_failure_unix)
                .or(health.last_recovery_unix)
                .unwrap_or(0);
            if last_activity > 0 && last_activity < stale_before {
                return None;
            }
            health.last_seen_unix = health.last_seen_unix.filter(|v| *v <= now);
            health.last_successful_connect_unix =
                health.last_successful_connect_unix.filter(|v| *v <= now);
            health.last_recovery_unix = health.last_recovery_unix.filter(|v| *v <= now);
            health.last_failure_unix = health.last_failure_unix.filter(|v| *v <= now);
            health
                .recent_failures_unix
                .retain(|ts| *ts <= now && *ts >= stale_before);
            if health.recent_failures_unix.len() > RECENT_FAILURES_KEEP {
                let keep_from = health.recent_failures_unix.len() - RECENT_FAILURES_KEEP;
                health.recent_failures_unix = health.recent_failures_unix.split_off(keep_from);
            }
            if health.next_retry_unix > now.saturating_add(PEER_RECORD_MAX_AGE_SECS) {
                health.next_retry_unix = now;
            }
            if health.suppressed_until_unix > now.saturating_add(PEER_RECORD_MAX_AGE_SECS) {
                health.suppressed_until_unix = 0;
            }
            health.connected = false;
            Some((peer, health))
        })
        .collect()
}

fn persist_peer_state_if_configured(state: &InnerState) {
    if let Some(path) = state.peer_state_path.as_ref() {
        persist_peer_book(path, &state.peer_book);
    }
}

fn register_peer_result(inner: &Arc<Mutex<InnerState>>, peer: &str, success: bool) {
    register_peer_result_at(inner, peer, success, now_unix());
}

fn register_peer_result_at(inner: &Arc<Mutex<InnerState>>, peer: &str, success: bool, now: u64) {
    if let Ok(mut guard) = inner.lock() {
        guard.peer_reconnect_attempts = guard.peer_reconnect_attempts.saturating_add(1);
        let mut counted_cooldown_suppression = false;
        let mut counted_flap_suppression = false;
        let mut trigger_rebroadcast_window = false;
        let mut suppressed_dial = false;
        {
            let local_chain_id = guard.chain_id.clone();
            let mode = guard.mode.clone();
            let health = guard.peer_book.entry(peer.to_string()).or_default();
            if now.saturating_sub(health.dial_window_started_unix) >= PEER_DIAL_ATTEMPT_WINDOW_SECS
            {
                health.dial_window_started_unix = now;
                health.dial_attempts_in_window = 0;
            }
            health.dial_attempts_in_window = health.dial_attempts_in_window.saturating_add(1);
            if !success && health.dial_attempts_in_window > PEER_MAX_DIAL_ATTEMPTS_PER_WINDOW {
                health.cooldown_suppressed_count =
                    health.cooldown_suppressed_count.saturating_add(1);
                health.next_retry_unix = health
                    .next_retry_unix
                    .max(now.saturating_add(BACKOFF_MAX_SECS));
                health.suppressed_until_unix =
                    health.suppressed_until_unix.max(health.next_retry_unix);
                counted_cooldown_suppression = true;
                suppressed_dial = true;
            }
            if suppressed_dial {
                health.last_seen_unix = Some(now);
            } else {
                health.reconnect_attempts = health.reconnect_attempts.saturating_add(1);
                health.last_seen_unix = Some(now);
                if success {
                    let remote_chain_compatible = health
                        .remote_chain_id
                        .as_deref()
                        .is_none_or(|remote| remote == local_chain_id.as_str());
                    health.connected = true;
                    health.fail_streak = 0;
                    health.next_retry_unix = now;
                    trigger_rebroadcast_window = true;
                    let success_bonus = if health.score < 0 {
                        PEER_SUCCESS_BASE_BONUS + 4
                    } else {
                        PEER_SUCCESS_BASE_BONUS
                    };
                    health.score =
                        (health.score + success_bonus).clamp(PEER_SCORE_MIN, PEER_SCORE_MAX);
                    health.recovery_success_count = health.recovery_success_count.saturating_add(1);
                    health.last_recovery_unix = Some(now);
                    health.last_successful_connect_unix = Some(now);
                    if mode_connected_peers_are_real_network(&mode) {
                        health.chain_id_compatible = remote_chain_compatible;
                    }
                    if health
                        .last_failure_unix
                        .map(|last_fail| now.saturating_sub(last_fail) <= FLAP_WINDOW.as_secs())
                        .unwrap_or(false)
                    {
                        health.flap_events = health.flap_events.saturating_add(1);
                    } else {
                        health.flap_events = 0;
                    }
                    health.suppressed_until_unix = 0;
                } else {
                    let previous_next_retry_unix = health.next_retry_unix;
                    if health.next_retry_unix > now {
                        health.cooldown_suppressed_count =
                            health.cooldown_suppressed_count.saturating_add(1);
                        counted_cooldown_suppression = true;
                    }
                    health.connected = false;
                    health.fail_streak = health.fail_streak.saturating_add(1);
                    let adaptive_penalty = PEER_FAILURE_BASE_PENALTY
                        + (health.fail_streak as i32 * PEER_FAILURE_STREAK_PENALTY)
                        + (health.recent_failures_unix.len() as i32 * PEER_FAILURE_RECENT_PENALTY);
                    health.score =
                        (health.score - adaptive_penalty).clamp(PEER_SCORE_MIN, PEER_SCORE_MAX);
                    let exp = health.fail_streak.min(BACKOFF_EXP_CAP);
                    let base_backoff = BACKOFF_BASE_SECS.saturating_pow(exp);
                    let bounded_backoff = base_backoff.min(BACKOFF_MAX_SECS);
                    let mut next_retry_unix =
                        now.saturating_add(bounded_backoff + peer_jitter(peer));
                    if health
                        .last_recovery_unix
                        .map(|last_ok| now.saturating_sub(last_ok) <= FLAP_WINDOW.as_secs())
                        .unwrap_or(false)
                    {
                        health.flap_events = health.flap_events.saturating_add(1);
                    } else {
                        health.flap_events = 0;
                    }
                    if health.flap_events >= 2 {
                        let flap_cooldown =
                            FLAP_BASE_COOLDOWN.saturating_mul(health.flap_events as u64);
                        health.suppressed_until_unix = now.saturating_add(flap_cooldown);
                        next_retry_unix = next_retry_unix.max(health.suppressed_until_unix);
                        health.flap_suppressed_count =
                            health.flap_suppressed_count.saturating_add(1);
                        counted_flap_suppression = true;
                    }
                    health.last_failure_unix = Some(now);
                    health.recent_failures_unix.push(now);
                    if health.recent_failures_unix.len() > RECENT_FAILURES_KEEP {
                        let keep_from = health.recent_failures_unix.len() - RECENT_FAILURES_KEEP;
                        health.recent_failures_unix =
                            health.recent_failures_unix.split_off(keep_from);
                    }
                    health.next_retry_unix = next_retry_unix.max(previous_next_retry_unix);
                }
            }
        }
        if suppressed_dial {
            guard.peer_suppressed_dial_count = guard.peer_suppressed_dial_count.saturating_add(1);
        }
        if trigger_rebroadcast_window {
            guard.recovery_rebroadcast_generation =
                guard.recovery_rebroadcast_generation.saturating_add(1);
            guard.recovery_rebroadcast_until_unix =
                now.saturating_add(RECOVERY_REBROADCAST_GRACE_SECS);
        }
        if success {
            guard.peer_recovery_success_count = guard.peer_recovery_success_count.saturating_add(1);
            guard.last_peer_recovery_unix = Some(now);
        }
        if counted_cooldown_suppression {
            guard.peer_cooldown_suppressed_count =
                guard.peer_cooldown_suppressed_count.saturating_add(1);
        }
        if counted_flap_suppression {
            guard.peer_flap_suppressed_count = guard.peer_flap_suppressed_count.saturating_add(1);
        }

        refresh_connected_peers_from_health(&mut guard);
        persist_peer_state_if_configured(&guard);
    }
}

fn record_publish(
    inner: &Arc<Mutex<InnerState>>,
    topic: &str,
    message_kind: &str,
    message_id: &str,
) {
    if let Ok(mut guard) = inner.lock() {
        guard.publish_attempts += 1;
        guard.broadcasted_messages += 1;
        guard.last_message_kind = Some(message_kind.to_string());
        guard.seen_message_ids.insert(message_id.to_string());
        *guard
            .per_topic_publishes
            .entry(topic.to_string())
            .or_insert(0) += 1;
    }
}

fn trim_old_entries(seen: &mut HashMap<String, u64>, now: u64, window_secs: u64) {
    let keep_after = now.saturating_sub(window_secs);
    seen.retain(|_, seen_at| *seen_at >= keep_after);
    if seen.len() > MAX_DEDUP_TRACKED_IDS {
        let mut entries = seen
            .iter()
            .map(|(id, seen_at)| (id.clone(), *seen_at))
            .collect::<Vec<_>>();
        entries.sort_by_key(|(_, seen_at)| *seen_at);
        let remove_count = seen.len().saturating_sub(MAX_DEDUP_TRACKED_IDS);
        for (id, _) in entries.into_iter().take(remove_count) {
            seen.remove(&id);
        }
    }
}

fn trim_inbound_seen_cache(state: &mut InnerState, now: u64, ttl_secs: u64) {
    state
        .inbound_seen_cache
        .retain(|_, entry| now.saturating_sub(entry.last_seen_unix) <= ttl_secs);
    if state.inbound_seen_cache.len() > MAX_DEDUP_TRACKED_IDS {
        let mut entries = state
            .inbound_seen_cache
            .iter()
            .map(|(id, entry)| (id.clone(), entry.last_seen_unix))
            .collect::<Vec<_>>();
        entries.sort_by_key(|(_, last_seen)| *last_seen);
        let remove_count = state
            .inbound_seen_cache
            .len()
            .saturating_sub(MAX_DEDUP_TRACKED_IDS);
        for (id, _) in entries.into_iter().take(remove_count) {
            state.inbound_seen_cache.remove(&id);
        }
    }
}

fn mark_inbound_seen_with_metadata(
    state: &mut InnerState,
    id: String,
    block_hash: Option<String>,
    txid: Option<String>,
    peer_source: Option<&str>,
    ttl_secs: u64,
    now: u64,
) -> bool {
    trim_old_entries(&mut state.inbound_seen_at_unix, now, ttl_secs);
    trim_inbound_seen_cache(state, now, ttl_secs);
    match state.inbound_seen_cache.get_mut(&id) {
        Some(entry) if now.saturating_sub(entry.last_seen_unix) <= ttl_secs => {
            entry.last_seen_unix = now;
            if entry.peer_source.is_none() {
                entry.peer_source = peer_source.map(str::to_string);
            }
            state.inbound_seen_at_unix.insert(id, now);
            false
        }
        _ => {
            state.inbound_seen_at_unix.insert(id.clone(), now);
            state.seen_message_ids.insert(id.clone());
            if let Some(hash) = block_hash.as_ref() {
                state.known_block_hashes.insert(hash.clone());
            }
            if let Some(tx) = txid.as_ref() {
                state.known_txids.insert(tx.clone());
            }
            state.inbound_seen_cache.insert(
                id.clone(),
                SeenCacheEntry {
                    message_id: id,
                    block_hash,
                    txid,
                    first_seen_unix: now,
                    last_seen_unix: now,
                    peer_source: peer_source.map(str::to_string),
                },
            );
            true
        }
    }
}

/// Undo [`mark_inbound_block_seen`] for inventory hashes whose event the
/// inbound queue refused, so a later inventory can request them again.
fn unmark_refused_inventory(state: &mut InnerState, hashes: &[PulseHash]) {
    for hash in hashes {
        let id = format!("block-inv:{}", hash);
        state.inbound_seen_at_unix.remove(&id);
        state.seen_message_ids.remove(&id);
        state.inbound_seen_cache.remove(&id);
        let still_seen = state
            .inbound_seen_cache
            .values()
            .any(|entry| entry.block_hash.as_deref() == Some(hash.as_str()));
        if !still_seen {
            state.known_block_hashes.remove(hash);
        }
        state.inv_hashes_requested = state.inv_hashes_requested.saturating_sub(1);
    }
    note_drop_reason(state, "inv_block_queue_full".into());
}

fn mark_inbound_id_seen(state: &mut InnerState, id: String, now: u64) -> bool {
    mark_inbound_seen_with_metadata(state, id, None, None, None, MESSAGE_DEDUP_WINDOW_SECS, now)
}

fn mark_inbound_block_seen(
    state: &mut InnerState,
    id: String,
    block_hash: String,
    peer_source: Option<&str>,
    now: u64,
) -> bool {
    mark_inbound_seen_with_metadata(
        state,
        id,
        Some(block_hash),
        None,
        peer_source,
        MESSAGE_DEDUP_WINDOW_SECS,
        now,
    )
}

fn mark_inbound_tx_seen(
    state: &mut InnerState,
    id: String,
    txid: String,
    peer_source: Option<&str>,
    now: u64,
) -> bool {
    mark_inbound_seen_with_metadata(
        state,
        id,
        None,
        Some(txid),
        peer_source,
        TX_INBOUND_DEDUP_WINDOW_SECS,
        now,
    )
}

fn admit_inbound_tx_rate(state: &mut InnerState, now: u64) -> bool {
    if now.saturating_sub(state.tx_inbound_rate_window_started_unix) >= TX_INBOUND_RATE_WINDOW_SECS
    {
        state.tx_inbound_rate_window_started_unix = now;
        state.tx_inbound_rate_window_count = 0;
    }
    if state.tx_inbound_rate_window_count < TX_INBOUND_SOFT_MAX_PER_WINDOW {
        state.tx_inbound_rate_window_count = state.tx_inbound_rate_window_count.saturating_add(1);
        return true;
    }
    false
}

/// Same freshness rule `mark_inbound_seen_with_metadata` uses to report a
/// duplicate, without touching the cache.
fn inbound_block_recently_seen(state: &InnerState, id: &str, now: u64) -> bool {
    state
        .inbound_seen_cache
        .get(id)
        .is_some_and(|entry| now.saturating_sub(entry.last_seen_unix) <= MESSAGE_DEDUP_WINDOW_SECS)
}

/// Whether the current unique-block budget window is exhausted, without
/// touching it. A window that has already elapsed is not exhausted: the next
/// admission would reset it.
fn unique_block_budget_window_exhausted(state: &InnerState, now: u64) -> bool {
    now.saturating_sub(state.inbound_unique_block_window_started_unix)
        < INBOUND_UNIQUE_BLOCK_WINDOW_SECS
        && state.inbound_unique_block_window_count >= INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW
}

/// Admit one new inbound block against the network-wide unique-block budget.
///
/// Duplicates never reach this (the caller checks first), so blocks re-gossiped
/// by many peers count once. A refused block is not marked seen: a later
/// delivery or the sync path can still bring it in. The sending peer is not
/// penalised, because exhaustion is a global condition, not that peer's fault.
fn admit_inbound_unique_block(state: &mut InnerState, now: u64) -> bool {
    if now.saturating_sub(state.inbound_unique_block_window_started_unix)
        >= INBOUND_UNIQUE_BLOCK_WINDOW_SECS
    {
        state.inbound_unique_block_window_started_unix = now;
        state.inbound_unique_block_window_count = 0;
    }
    if state.inbound_unique_block_window_count < INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW {
        state.inbound_unique_block_window_count =
            state.inbound_unique_block_window_count.saturating_add(1);
        return true;
    }
    state.inbound_unique_block_budget_shed_total = state
        .inbound_unique_block_budget_shed_total
        .saturating_add(1);
    note_drop_reason(state, "inbound_unique_block_budget_exhausted".into());
    false
}

/// 64 lowercase-or-uppercase hex characters: the shape of a SHA-256 block
/// hash or merkle root. Only such values are bound to content by
/// `validate_inbound_block_shape`.
fn is_canonical_digest_hex(value: &str) -> bool {
    value.len() == 64 && value.chars().all(|ch| ch.is_ascii_hexdigit())
}

/// Whether this block's full content is bound to its hash, as required by the
/// generic-request budget bypass. It fails closed for anything else.
///
/// `validate_inbound_block_shape` binds the header to the hash and the
/// supplied txids to the merkle root, but only when both are canonical
/// digests. The merkle root commits to txids, not to transaction bodies, so
/// each txid is also recomputed from its body with the rule for its version:
/// v1 txids are chain-independent, v2 txids are bound to `chain_id`. Any
/// other version is not bound here.
///
/// The merkle tree pairs an odd last node with itself, so appending copies of
/// trailing txids (`[A, B, C]` -> `[A, B, C, C]`, or `[A..F]` ->
/// `[A..F, E, F]`) keeps the root. Core rejects such blocks as duplicate
/// transactions, so txids must also be unique. With unique txids and
/// domain-separated leaves and parents, the root fixes the exact transaction
/// list, so a bound block has the same content as the block that was mined.
fn inbound_block_content_is_bound(block: &Block, chain_id: &str) -> bool {
    if !is_canonical_digest_hex(&block.hash) || !is_canonical_digest_hex(&block.header.merkle_root)
    {
        return false;
    }
    let mut txids = HashSet::with_capacity(block.transactions.len());
    block
        .transactions
        .iter()
        .all(|tx| txids.insert(tx.txid.as_str()) && transaction_body_is_bound(tx, chain_id))
}

fn transaction_body_is_bound(tx: &Transaction, chain_id: &str) -> bool {
    match tx.version {
        TRANSACTION_VERSION_V1 => compute_txid(tx) == tx.txid,
        TRANSACTION_VERSION_V2 => compute_txid_v2(tx, chain_id).is_ok_and(|txid| txid == tx.txid),
        _ => false,
    }
}

/// A generic GetBlock registration. `id` is unique per registration (a
/// refresh gets a new one), so a release for a request that already ended
/// can never remove a newer registration of the same hash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GenericGetblockRegistration {
    requested_at_unix: u64,
    id: u64,
}

/// Undo a registration made in the same critical section as a failed
/// enqueue: put back the previous registration if it is still live,
/// otherwise remove the entry. Because nothing else can touch the table between the
/// registration and this call (same lock held throughout), this restores the
/// table to its prior live state and never grows it past the cap.
fn restore_generic_getblock_record(
    state: &mut InnerState,
    hash: &str,
    previous: Option<GenericGetblockRegistration>,
    now: u64,
) {
    match previous {
        Some(previous)
            if now.saturating_sub(previous.requested_at_unix)
                <= GENERIC_GETBLOCK_REQUEST_TTL_SECS =>
        {
            state
                .generic_getblock_registrations
                .insert(hash.to_string(), previous);
        }
        _ => {
            state.generic_getblock_registrations.remove(hash);
        }
    }
}

/// Remember a hash sent in a generic GetBlock so its answer can bypass the
/// unique-block budget. Expired entries are pruned first; when the table is
/// still full, a new hash is not tracked (a known hash is always refreshed).
/// Returns the new registration id, or `None` when the hash was not tracked.
fn record_generic_getblock_request(state: &mut InnerState, hash: &str, now: u64) -> Option<u64> {
    let requested = &mut state.generic_getblock_registrations;
    requested.retain(|_, registration| {
        now.saturating_sub(registration.requested_at_unix) <= GENERIC_GETBLOCK_REQUEST_TTL_SECS
    });
    if !requested.contains_key(hash) && requested.len() >= MAX_TRACKED_GENERIC_GETBLOCK_REQUESTS {
        return None;
    }
    state.generic_getblock_next_registration_id = state
        .generic_getblock_next_registration_id
        .saturating_add(1);
    let id = state.generic_getblock_next_registration_id;
    state.generic_getblock_registrations.insert(
        hash.to_string(),
        GenericGetblockRegistration {
            requested_at_unix: now,
            id,
        },
    );
    Some(id)
}

/// Whether `hash` was requested with a generic GetBlock within the TTL.
fn generic_getblock_recently_requested(state: &InnerState, hash: &str, now: u64) -> bool {
    state
        .generic_getblock_registrations
        .get(hash)
        .is_some_and(|registration| {
            now.saturating_sub(registration.requested_at_unix) <= GENERIC_GETBLOCK_REQUEST_TTL_SECS
        })
}

fn should_relay_outbound_tx(state: &mut InnerState, id: &str, now: u64) -> bool {
    trim_old_entries(
        &mut state.outbound_tx_seen_at_unix,
        now,
        TX_OUTBOUND_DEDUP_WINDOW_SECS,
    );
    match state.outbound_tx_seen_at_unix.get(id) {
        Some(last_seen) if now.saturating_sub(*last_seen) <= TX_OUTBOUND_DEDUP_WINDOW_SECS => {
            let mut recovery_relays =
                std::mem::take(&mut state.outbound_tx_recovery_relay_generation);
            let allow = should_allow_recovery_rebroadcast(
                state,
                &mut recovery_relays,
                state.recovery_rebroadcast_generation,
                state.recovery_rebroadcast_until_unix,
                id,
                now,
            );
            state.outbound_tx_recovery_relay_generation = recovery_relays;
            if allow {
                return true;
            }
            state.tx_outbound_duplicates_suppressed =
                state.tx_outbound_duplicates_suppressed.saturating_add(1);
            state.outbound_duplicates_suppressed =
                state.outbound_duplicates_suppressed.saturating_add(1);
            state.relay_loop_prevented = state.relay_loop_prevented.saturating_add(1);
            false
        }
        _ => true,
    }
}

fn admit_tx_relay_under_budget(state: &mut InnerState, tx_id: &str, fee: u64, now: u64) -> bool {
    if fee >= TX_PRIORITY_FEE_THRESHOLD {
        state.tx_outbound_priority_relayed = state.tx_outbound_priority_relayed.saturating_add(1);
        return true;
    }
    let under_load = state.queued_messages >= TX_BUDGET_LOAD_SHED_QUEUE_DEPTH_THRESHOLD;
    if !under_load {
        return true;
    }
    if now.saturating_sub(state.tx_budget_window_started_unix) >= TX_RELAY_BUDGET_WINDOW_SECS {
        state.tx_budget_window_started_unix = now;
        state.tx_budget_window_relays = 0;
    }
    if state.tx_budget_window_relays < TX_RELAY_BUDGET_PER_WINDOW {
        state.tx_budget_window_relays = state.tx_budget_window_relays.saturating_add(1);
        return true;
    }
    if message_id_hash(tx_id).is_multiple_of(TX_RELAY_BUDGET_OVERFLOW_SAMPLE_EVERY) {
        return true;
    }
    state.tx_outbound_budget_suppressed = state.tx_outbound_budget_suppressed.saturating_add(1);
    false
}

fn record_outbound_tx_relay(state: &mut InnerState, id: &str, now: u64) {
    let within_window = state
        .outbound_tx_seen_at_unix
        .get(id)
        .is_some_and(|last_seen| now.saturating_sub(*last_seen) <= TX_OUTBOUND_DEDUP_WINDOW_SECS);
    if within_window {
        if now <= state.recovery_rebroadcast_until_unix
            && state.recovery_rebroadcast_generation > 0
            && matches!(
                state.outbound_tx_recovery_relay_generation.get(id),
                Some(generation) if *generation == state.recovery_rebroadcast_generation
            )
        {
            state.tx_outbound_recovery_relayed =
                state.tx_outbound_recovery_relayed.saturating_add(1);
        }
    } else {
        state.tx_outbound_first_seen_relayed =
            state.tx_outbound_first_seen_relayed.saturating_add(1);
    }
    state.outbound_tx_seen_at_unix.insert(id.to_string(), now);
}

fn should_relay_outbound_block(state: &mut InnerState, id: &str, now: u64) -> bool {
    trim_old_entries(
        &mut state.outbound_block_seen_at_unix,
        now,
        BLOCK_OUTBOUND_DEDUP_WINDOW_SECS,
    );
    match state.outbound_block_seen_at_unix.get(id) {
        Some(last_seen) if now.saturating_sub(*last_seen) <= BLOCK_OUTBOUND_DEDUP_WINDOW_SECS => {
            let mut recovery_relays =
                std::mem::take(&mut state.outbound_block_recovery_relay_generation);
            if should_allow_recovery_rebroadcast(
                state,
                &mut recovery_relays,
                state.recovery_rebroadcast_generation,
                state.recovery_rebroadcast_until_unix,
                id,
                now,
            ) {
                state
                    .outbound_block_seen_at_unix
                    .insert(id.to_string(), now);
                state.block_outbound_recovery_relayed =
                    state.block_outbound_recovery_relayed.saturating_add(1);
                state.outbound_block_recovery_relay_generation = recovery_relays;
                return true;
            }
            state.outbound_block_recovery_relay_generation = recovery_relays;
            state.block_outbound_duplicates_suppressed =
                state.block_outbound_duplicates_suppressed.saturating_add(1);
            state.outbound_duplicates_suppressed =
                state.outbound_duplicates_suppressed.saturating_add(1);
            state.relay_loop_prevented = state.relay_loop_prevented.saturating_add(1);
            false
        }
        _ => {
            state
                .outbound_block_seen_at_unix
                .insert(id.to_string(), now);
            state.block_outbound_first_seen_relayed =
                state.block_outbound_first_seen_relayed.saturating_add(1);
            true
        }
    }
}

fn should_allow_recovery_rebroadcast(
    state: &mut InnerState,
    recovery_relays: &mut HashMap<String, u64>,
    current_generation: u64,
    recovery_until_unix: u64,
    id: &str,
    now: u64,
) -> bool {
    if current_generation == 0 || now > recovery_until_unix {
        return false;
    }
    if now.saturating_sub(state.recovery_rebroadcast_budget_window_started_unix)
        >= RECOVERY_REBROADCAST_BUDGET_WINDOW_SECS
    {
        state.recovery_rebroadcast_budget_window_started_unix = now;
        state.recovery_rebroadcast_budget_used = 0;
    }
    if state.recovery_rebroadcast_budget_used >= RECOVERY_REBROADCAST_BUDGET_PER_WINDOW {
        state.tx_outbound_recovery_budget_suppressed = state
            .tx_outbound_recovery_budget_suppressed
            .saturating_add(1);
        return false;
    }
    if recovery_relays.len() > MAX_DEDUP_TRACKED_IDS {
        recovery_relays.retain(|_, generation| *generation == current_generation);
    }
    match recovery_relays.get(id) {
        Some(previous_generation) if *previous_generation == current_generation => false,
        _ => {
            recovery_relays.insert(id.to_string(), current_generation);
            state.recovery_rebroadcast_budget_used =
                state.recovery_rebroadcast_budget_used.saturating_add(1);
            true
        }
    }
}

fn message_id_hash(id: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut hasher);
    hasher.finish()
}

fn note_swarm_event(inner: &Arc<Mutex<InnerState>>, label: impl Into<String>) {
    if let Ok(mut guard) = inner.lock() {
        guard.swarm_events_seen += 1;
        guard.last_swarm_event = Some(label.into());
    }
}

#[derive(Debug, Clone, Copy)]
enum PeerMessageOutcome {
    ValidRelay,
    Malformed,
    ChainMismatch,
    RateLimited,
    InvalidBlock,
    InvalidAnnouncement,
}

fn score_peer_message_outcome(
    state: &mut InnerState,
    peer: &str,
    outcome: PeerMessageOutcome,
    now: u64,
) {
    let local_chain_id = state.chain_id.clone();
    let outcome_reason = match outcome {
        PeerMessageOutcome::ValidRelay => None,
        PeerMessageOutcome::Malformed => Some("malformed_message"),
        PeerMessageOutcome::ChainMismatch => Some("chain_mismatch"),
        PeerMessageOutcome::RateLimited => Some("rate_limited"),
        PeerMessageOutcome::InvalidBlock => Some("invalid_block"),
        PeerMessageOutcome::InvalidAnnouncement => Some("invalid_announcement"),
    };
    let mut entered_recovery = false;
    {
        let health = state.peer_book.entry(peer.to_string()).or_default();
        health.last_seen_unix = Some(now);
        if let Some(reason) = outcome_reason {
            *state
                .peer_health_penalty_total
                .entry(reason.to_string())
                .or_insert(0) += 1;
            health.last_error = Some(reason.to_string());
            health.last_error_unix = Some(now);
            health.last_error_source = Some("peer_message_outcome".to_string());
        }
        match outcome {
            PeerMessageOutcome::ValidRelay => {
                health.remote_chain_id = Some(local_chain_id);
                health.chain_id_compatible = true;
                health.chain_mismatch_streak = 0;
                health.score =
                    (health.score + PEER_VALID_RELAY_BONUS).clamp(PEER_SCORE_MIN, PEER_SCORE_MAX);
                if health.fail_streak > 0 && health.score >= 80 {
                    health.fail_streak = health.fail_streak.saturating_sub(1);
                }
            }
            PeerMessageOutcome::Malformed => {
                health.chain_mismatch_streak = 0;
                health.score = (health.score - PEER_MALFORMED_MESSAGE_PENALTY)
                    .clamp(PEER_SCORE_MIN, PEER_SCORE_MAX);
                health.fail_streak = health.fail_streak.saturating_add(1);
                health.last_failure_unix = Some(now);
            }
            PeerMessageOutcome::ChainMismatch => {
                health.remote_chain_id = None;
                health.chain_id_compatible = false;
                health.connected = false;
                health.chain_mismatch_streak = health.chain_mismatch_streak.saturating_add(1);
                let penalty = PEER_CHAIN_MISMATCH_PENALTY
                    + (health.chain_mismatch_streak.saturating_sub(1) as i32 * 4);
                health.score = (health.score - penalty).clamp(PEER_SCORE_MIN, PEER_SCORE_MAX);
                health.fail_streak = health.fail_streak.saturating_add(1);
                health.last_failure_unix = Some(now);
                if health.chain_mismatch_streak >= 3 {
                    let cooldown =
                        FLAP_BASE_COOLDOWN.saturating_mul(health.chain_mismatch_streak as u64);
                    health.suppressed_until_unix = health
                        .suppressed_until_unix
                        .max(now.saturating_add(cooldown));
                    health.next_retry_unix =
                        health.next_retry_unix.max(health.suppressed_until_unix);
                }
            }
            PeerMessageOutcome::RateLimited => {
                health.last_rate_limited_unix = Some(now);
                health.score =
                    (health.score - PEER_RATE_LIMIT_PENALTY).clamp(PEER_SCORE_MIN, PEER_SCORE_MAX);
                health.fail_streak = health.fail_streak.saturating_add(1);
                health.last_failure_unix = Some(now);
            }
            PeerMessageOutcome::InvalidBlock => {
                health.chain_mismatch_streak = 0;
                health.score = (health.score - PEER_INVALID_BLOCK_PENALTY)
                    .clamp(PEER_SCORE_MIN, PEER_SCORE_MAX);
                health.fail_streak = health.fail_streak.saturating_add(1);
                health.invalid_block_announce_streak =
                    health.invalid_block_announce_streak.saturating_add(1);
                health.last_failure_unix = Some(now);
                if health.invalid_block_announce_streak
                    >= PEER_INVALID_BLOCK_ANNOUNCE_COOLDOWN_THRESHOLD
                {
                    health.suppressed_until_unix = health
                        .suppressed_until_unix
                        .max(now.saturating_add(PEER_INVALID_BLOCK_ANNOUNCE_COOLDOWN_SECS));
                    health.next_retry_unix =
                        health.next_retry_unix.max(health.suppressed_until_unix);
                }
            }
            PeerMessageOutcome::InvalidAnnouncement => {
                health.score = (health.score - PEER_INVALID_ANNOUNCEMENT_PENALTY)
                    .clamp(PEER_SCORE_MIN, PEER_SCORE_MAX);
                health.fail_streak = health.fail_streak.saturating_add(1);
                health.invalid_block_announce_streak =
                    health.invalid_block_announce_streak.saturating_add(1);
                health.last_failure_unix = Some(now);
                if health.invalid_block_announce_streak
                    >= PEER_INVALID_BLOCK_ANNOUNCE_COOLDOWN_THRESHOLD
                {
                    health.suppressed_until_unix = health
                        .suppressed_until_unix
                        .max(now.saturating_add(PEER_INVALID_BLOCK_ANNOUNCE_COOLDOWN_SECS));
                    health.next_retry_unix =
                        health.next_retry_unix.max(health.suppressed_until_unix);
                }
            }
        }
        if outcome_reason.is_some() {
            health.recent_failures_unix.push(now);
            if health.recent_failures_unix.len() > RECENT_FAILURES_KEEP {
                let keep_from = health.recent_failures_unix.len() - RECENT_FAILURES_KEEP;
                health.recent_failures_unix = health.recent_failures_unix.split_off(keep_from);
            }
            if health.score < 40 || health.fail_streak >= 5 {
                health.connected = false;
                health.next_retry_unix = health
                    .next_retry_unix
                    .max(now.saturating_add(BACKOFF_MAX_SECS / 2));
            }
            entered_recovery = !health.connected
                || health.next_retry_unix > now
                || health.suppressed_until_unix > now;
        }
    }
    if let Some(reason) = outcome_reason {
        state
            .last_error_by_peer
            .insert(peer.to_string(), reason.to_string());
        state.peer_penalties = state.peer_penalties.saturating_add(1);
        if entered_recovery {
            let disconnect_reason = format!("peer_health:{reason}");
            *state
                .disconnect_reason_counts
                .entry(disconnect_reason)
                .or_insert(0) += 1;
            record_peer_lifecycle_event(state, "peer_health_recovery");
        }
    }
}

fn private_rehearsal_min_useful_peer_target(state: &InnerState) -> usize {
    let configured_bootnodes = state
        .bootnodes_configured
        .iter()
        .filter(|addr| parse_bootnode_multiaddr(addr).is_some())
        .count();
    let known_peers = state.peer_book.len().max(configured_bootnodes);
    if known_peers >= 4 {
        4
    } else if known_peers >= 2 || !state.bootnodes_configured.is_empty() {
        2.min(known_peers.max(1))
    } else {
        1
    }
}

fn useful_peer_count(state: &InnerState) -> usize {
    if !state.connected_peers.is_empty() {
        return state.connected_peers.len();
    }
    state
        .active_connections
        .iter()
        .filter(|(peer_id, connections)| {
            **connections > 0
                && state
                    .peer_book
                    .get(*peer_id)
                    .map(|health| health.chain_id_compatible)
                    .unwrap_or(true)
        })
        .count()
}

fn peer_recovery_state(state: &InnerState) -> String {
    let useful = useful_peer_count(state);
    let target = private_rehearsal_min_useful_peer_target(state);
    if useful == 0 && target > 0 {
        "isolated".to_string()
    } else if useful < target {
        "below_target".to_string()
    } else {
        "healthy".to_string()
    }
}

fn enforce_connectivity_aware_cooldown_floor(state: &mut InnerState, now: u64) {
    let target = private_rehearsal_min_useful_peer_target(state);
    let active_count = useful_peer_count(state);
    if active_count == 0 && (!state.bootnodes_configured.is_empty() || !state.peer_book.is_empty())
    {
        state.peer_zero_since_unix.get_or_insert(now);
        if !state.bootnodes_configured.is_empty() {
            let mut zero_peer_attempts_scheduled = 0u64;
            for bootnode in &state.bootnodes_configured {
                if let Some((peer_id, _)) = parse_bootnode_multiaddr(bootnode) {
                    let peer = peer_id.to_string();
                    state.bootnode_next_redial_at.insert(peer.clone(), now);
                    state
                        .bootnode_redial_backoff_secs
                        .entry(peer.clone())
                        .or_insert(1);
                    if !state.pending_bootnode_dials.contains(&peer)
                        && state.peer_zero_reconnect_pending.insert(peer)
                    {
                        zero_peer_attempts_scheduled =
                            zero_peer_attempts_scheduled.saturating_add(1);
                    }
                }
            }
            if zero_peer_attempts_scheduled > 0 {
                state.peer_zero_reconnect_attempt_total = state
                    .peer_zero_reconnect_attempt_total
                    .saturating_add(zero_peer_attempts_scheduled);
                state.last_peer_reconnect_blocked_reason = None;
            }
        }
    } else if active_count > 0 {
        let completed_zero_peer_attempts = state
            .peer_zero_reconnect_pending
            .iter()
            .filter(|peer| state.active_connections.get(*peer).copied().unwrap_or(0) > 0)
            .cloned()
            .collect::<Vec<_>>();
        for peer in completed_zero_peer_attempts {
            state.peer_zero_reconnect_pending.remove(&peer);
            if state.peer_zero_reconnect_attempt_total > state.peer_zero_reconnect_success_total {
                state.peer_zero_reconnect_success_total =
                    state.peer_zero_reconnect_success_total.saturating_add(1);
            }
        }
        if state.peer_zero_reconnect_pending.is_empty() {
            state.peer_zero_since_unix = None;
        }
        state.last_peer_reconnect_blocked_reason = None;
    } else if active_count == 0
        && state.bootnodes_configured.is_empty()
        && state.peer_book.is_empty()
    {
        state.last_peer_reconnect_blocked_reason =
            if mode_connected_peers_are_real_network(&state.mode) && !state.listening.is_empty() {
                Some("bootnode_root_no_inbound_peers_counted".to_string())
            } else {
                Some("no_configured_peers".to_string())
            };
    }
    if state.peer_book.is_empty() || active_count >= target {
        if active_count >= target && target > 0 {
            state.peer_min_target_recovered_total =
                state.peer_min_target_recovered_total.saturating_add(1);
            if state.peer_below_target_since_unix.take().is_some() {
                state.peer_min_target_reconnect_success_total = state
                    .peer_min_target_reconnect_success_total
                    .saturating_add(1);
            }
            state.peer_below_target_blocked_reason = None;
        }
        return;
    }
    state.peer_below_target_since_unix.get_or_insert(now);
    state.peer_min_target_missed_total = state.peer_min_target_missed_total.saturating_add(1);
    let needed = target.saturating_sub(active_count);
    let mut scheduled = 0usize;
    for bootnode in &state.bootnodes_configured {
        if scheduled >= needed {
            break;
        }
        if let Some((peer_id, _)) = parse_bootnode_multiaddr(bootnode) {
            let peer = peer_id.to_string();
            if state.active_connections.get(&peer).copied().unwrap_or(0) > 0
                || state.pending_bootnode_dials.contains(&peer)
            {
                continue;
            }
            state.bootnode_next_redial_at.insert(peer.clone(), now);
            state.bootnode_redial_backoff_secs.entry(peer).or_insert(1);
            scheduled = scheduled.saturating_add(1);
        }
    }
    if scheduled > 0 {
        state.peer_min_target_reconnect_attempt_total = state
            .peer_min_target_reconnect_attempt_total
            .saturating_add(scheduled as u64);
    }
    let mut bypassed = 0usize;
    let mut rate_limited = 0usize;
    for health in state.peer_book.values_mut() {
        if bypassed >= needed {
            break;
        }
        if health.connected {
            continue;
        }
        if peer_rate_limited_recently(health, now) {
            rate_limited = rate_limited.saturating_add(1);
            health.last_rate_limited_unix = None;
        }
        let suppressed = health.suppressed_until_unix > now || health.next_retry_unix > now;
        if suppressed || active_count == 0 {
            health.suppressed_until_unix = now;
            health.next_retry_unix = now;
            bypassed = bypassed.saturating_add(1);
        }
    }
    if bypassed > 0 {
        state.peer_cooldown_bypassed_for_connectivity_total = state
            .peer_cooldown_bypassed_for_connectivity_total
            .saturating_add(bypassed as u64);
        state.peer_reconnect_suppressed_by_cooldown_total = state
            .peer_reconnect_suppressed_by_cooldown_total
            .saturating_add(bypassed as u64);
        state.last_peer_reconnect_blocked_reason = None;
        state.peer_below_target_blocked_reason = if scheduled > 0 {
            Some("bootnode_redial_scheduled".to_string())
        } else {
            None
        };
    } else if scheduled > 0 {
        state.peer_below_target_blocked_reason = Some("bootnode_redial_scheduled".to_string());
    } else if active_count == 0 {
        state.last_peer_reconnect_blocked_reason = Some("no_eligible_peer_after_floor".to_string());
        state.peer_below_target_blocked_reason = Some("no_eligible_peer_after_floor".to_string());
    } else {
        state.peer_below_target_blocked_reason = Some("no_disconnected_peer_available".to_string());
    }
    if rate_limited > 0 {
        state.peer_reconnect_suppressed_by_rate_limit_total = state
            .peer_reconnect_suppressed_by_rate_limit_total
            .saturating_add(rate_limited as u64);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MessageClass {
    Control,
    Gossip,
    RecoveryRequest,
    RecoveryResponse,
    Transactions,
}

impl MessageClass {
    fn as_str(self) -> &'static str {
        match self {
            MessageClass::Control => "control",
            MessageClass::Gossip => "gossip",
            MessageClass::RecoveryRequest => "recovery_request",
            MessageClass::RecoveryResponse => "recovery_response",
            MessageClass::Transactions => "transactions",
        }
    }
}

fn classify_network_message(msg: &NetworkMessage) -> MessageClass {
    match msg {
        NetworkMessage::GetTips { .. }
        | NetworkMessage::Tips { .. }
        | NetworkMessage::Reject { .. }
        | NetworkMessage::Error { .. } => MessageClass::Control,
        NetworkMessage::InvBlock { .. }
        | NetworkMessage::NewBlock { .. }
        | NetworkMessage::Block { .. }
        | NetworkMessage::BlockAnnounce { .. }
        | NetworkMessage::NewBlockHash { .. } => MessageClass::Gossip,
        NetworkMessage::GetHeaders { .. }
        | NetworkMessage::GetBlock { .. }
        | NetworkMessage::GetBlockHeaders { .. } => MessageClass::RecoveryRequest,
        NetworkMessage::Headers { .. }
        | NetworkMessage::BlockData { .. }
        | NetworkMessage::BlockHeaders { .. } => MessageClass::RecoveryResponse,
        NetworkMessage::NewTransaction { .. } => MessageClass::Transactions,
    }
}

fn note_message_rate_limited(
    state: &mut InnerState,
    class: MessageClass,
    kind: &str,
    requested_blockdata: Option<bool>,
) {
    state.peer_message_rate_limited_count = state.peer_message_rate_limited_count.saturating_add(1);
    *state
        .peer_rate_limit_by_kind_total
        .entry(kind.to_string())
        .or_insert(0) += 1;
    *state
        .message_rate_limited_total
        .entry(format!("class={},kind={}", class.as_str(), kind))
        .or_insert(0) += 1;
    if matches!(
        class,
        MessageClass::RecoveryRequest | MessageClass::RecoveryResponse
    ) {
        state.recovery_queue_delayed_total = state.recovery_queue_delayed_total.saturating_add(1);
    }
    match requested_blockdata {
        Some(true) => {
            state.requested_blockdata_rate_limited_total = state
                .requested_blockdata_rate_limited_total
                .saturating_add(1);
        }
        Some(false) => {
            state.unsolicited_blockdata_rate_limited_total = state
                .unsolicited_blockdata_rate_limited_total
                .saturating_add(1);
        }
        None => {}
    }
}

fn admit_peer_inbound_message(
    state: &mut InnerState,
    peer: Option<&str>,
    now: u64,
    class: MessageClass,
    kind: &str,
    requested_blockdata: Option<bool>,
) -> bool {
    let Some(peer) = peer else {
        return true;
    };
    let health = state.peer_book.entry(peer.to_string()).or_default();
    if now.saturating_sub(health.inbound_window_started_unix) >= PEER_INBOUND_RATE_WINDOW_SECS {
        health.inbound_window_started_unix = now;
        health.inbound_window_count = 0;
        health.inbound_class_window_count.clear();
    }
    let class_count = health
        .inbound_class_window_count
        .entry(class.as_str().to_string())
        .or_insert(0);
    *class_count = class_count.saturating_add(1);
    let class_limit = match class {
        MessageClass::Control => PEER_MAX_INBOUND_MESSAGES_PER_WINDOW,
        MessageClass::RecoveryRequest | MessageClass::RecoveryResponse => {
            PEER_MAX_INBOUND_MESSAGES_PER_WINDOW.saturating_mul(3)
        }
        MessageClass::Gossip | MessageClass::Transactions => PEER_MAX_INBOUND_MESSAGES_PER_WINDOW,
    };
    if *class_count <= class_limit {
        return true;
    }
    note_message_rate_limited(state, class, kind, requested_blockdata);
    if state.active_connections.len() <= private_rehearsal_min_useful_peer_target(state) {
        state.peer_rate_limit_recovery_suppressed_total = state
            .peer_rate_limit_recovery_suppressed_total
            .saturating_add(1);
    }
    if !matches!(
        class,
        MessageClass::RecoveryRequest | MessageClass::RecoveryResponse
    ) {
        score_peer_message_outcome(state, peer, PeerMessageOutcome::RateLimited, now);
    }
    false
}

fn protocol_block_hash(header: &BlockHeader, chain_id: &str) -> Option<String> {
    match header.version {
        BLOCK_HEADER_VERSION_V1 => Some(compute_block_hash(header)),
        BLOCK_HEADER_VERSION_V2 => compute_block_hash_v2(header, chain_id).ok(),
        _ => None,
    }
}

/// How a `BlockData` response relates to our outstanding GetBlock requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockDataCorrelation {
    Matches,
    AlreadyCompleted,
    WrongPeer,
    WrongHash,
    UnknownRequest,
}

/// Classify a response against `outstanding_getblock_requests` without
/// changing it. Completion is committed separately, after validation.
fn classify_block_data_correlation(
    state: &InnerState,
    request_id: &str,
    source_peer: Option<&str>,
    block_hash: &str,
    request_hash: Option<&PulseHash>,
) -> BlockDataCorrelation {
    let Some(outstanding) = state.outstanding_getblock_requests.get(request_id) else {
        return BlockDataCorrelation::UnknownRequest;
    };
    if outstanding.completed {
        BlockDataCorrelation::AlreadyCompleted
    } else if source_peer != Some(outstanding.target_peer_id.as_str()) {
        BlockDataCorrelation::WrongPeer
    } else if outstanding.block_hash != block_hash || request_hash != Some(&outstanding.block_hash)
    {
        BlockDataCorrelation::WrongHash
    } else {
        BlockDataCorrelation::Matches
    }
}

/// Record why this node dropped something. On the swarm task this also marks
/// the gossip message being dispatched as dropped, so it is not forwarded
/// (#1757); the mark is thread-local, so a drop another task records at the
/// same time (an outbound broadcast) cannot affect this message's verdict.
fn note_drop_reason(state: &mut InnerState, reason: String) {
    state.last_drop_reason = Some(reason);
    gossip_relay::note_dispatch_drop();
}

/// A dropped BlockData that answers a GetBlock seen in transit is still
/// forwarded, once per request (#1757).
fn note_transit_answer(state: &mut InnerState, key: Option<&gossip_relay::TransitGetBlock>) {
    if key.is_some_and(|key| state.transit_getblocks.take(key, now_unix())) {
        state.gossip_relay_transit_answer = true;
    }
}

/// What dispatch did with one gossip message, used to decide whether
/// gossipsub may forward it (#1757). Dispatch runs synchronously on the swarm
/// task; every drop it records sets a thread-local mark, which other tasks
/// (outbound broadcasts) cannot touch. The shed and rate-limit counters are
/// only ever advanced by inbound dispatch.
struct GossipDispatchMarks {
    shed_total: u64,
    rate_limited_total: u64,
}

impl GossipDispatchMarks {
    fn take(inner: &Arc<Mutex<InnerState>>) -> Self {
        gossip_relay::reset_dispatch_drop();
        let Ok(mut guard) = inner.lock() else {
            return Self {
                shed_total: u64::MAX,
                rate_limited_total: u64::MAX,
            };
        };
        guard.gossip_relay_transit_answer = false;
        Self {
            shed_total: guard.inbound_unique_block_budget_shed_total,
            rate_limited_total: guard.peer_message_rate_limited_count,
        }
    }

    /// Forward what this node kept, and answers to transit requests even
    /// when it dropped them. Anything else it shed, rate-limited, refused at
    /// a full inbound queue or dropped is ignored: not forwarded, and the
    /// sender is not penalised by gossipsub, since shedding is local.
    fn relay_verdict(self, inner: &Arc<Mutex<InnerState>>) -> gossipsub::MessageAcceptance {
        let marked = gossip_relay::take_dispatch_drop();
        let Ok(mut guard) = inner.lock() else {
            return gossipsub::MessageAcceptance::Ignore;
        };
        let dropped = marked
            || guard.inbound_unique_block_budget_shed_total != self.shed_total
            || guard.peer_message_rate_limited_count != self.rate_limited_total;
        let transit_answer = std::mem::take(&mut guard.gossip_relay_transit_answer);
        if !dropped {
            gossipsub::MessageAcceptance::Accept
        } else if transit_answer {
            guard.gossip_relay_transit_answers_forwarded_total = guard
                .gossip_relay_transit_answers_forwarded_total
                .saturating_add(1);
            gossipsub::MessageAcceptance::Accept
        } else {
            guard.gossip_relay_withheld_total = guard.gossip_relay_withheld_total.saturating_add(1);
            gossipsub::MessageAcceptance::Ignore
        }
    }
}

/// Count a response that cannot complete its request and record the drop.
fn note_uncorrelated_block_data(state: &mut InnerState, correlation: BlockDataCorrelation) {
    match correlation {
        BlockDataCorrelation::Matches => return,
        BlockDataCorrelation::AlreadyCompleted => {
            state.duplicate_correlated_response_total =
                state.duplicate_correlated_response_total.saturating_add(1);
        }
        BlockDataCorrelation::WrongPeer => {
            state.wrong_peer_response_total = state.wrong_peer_response_total.saturating_add(1);
        }
        BlockDataCorrelation::WrongHash => {
            state.wrong_hash_response_total = state.wrong_hash_response_total.saturating_add(1);
        }
        BlockDataCorrelation::UnknownRequest => {
            state.unknown_request_response_total =
                state.unknown_request_response_total.saturating_add(1);
        }
    }
    note_drop_reason(state, "uncorrelated_block_data_response".into());
}

/// Record an inbound block rejected before queueing and penalise its sender.
fn record_invalid_inbound_block(
    inner: &Arc<Mutex<InnerState>>,
    source_peer: Option<&str>,
    drop_reason: String,
) {
    let Ok(mut guard) = inner.lock() else {
        return;
    };
    guard.blocks_received = guard.blocks_received.saturating_add(1);
    guard.invalid_blocks_received = guard.invalid_blocks_received.saturating_add(1);
    note_drop_reason(&mut guard, drop_reason);
    if let Some(peer) = source_peer {
        score_peer_message_outcome(
            &mut guard,
            peer,
            PeerMessageOutcome::InvalidBlock,
            now_unix(),
        );
        refresh_connected_peers_from_health(&mut guard);
        persist_peer_state_if_configured(&guard);
    }
}

fn validate_inbound_block_shape(block: &Block, chain_id: &str) -> Result<(), &'static str> {
    if block.hash.is_empty() {
        return Err("empty_block_hash");
    }
    let mut parents = HashSet::new();
    for parent in &block.header.parents {
        if parent.is_empty() || !parents.insert(parent) {
            return Err("invalid_parent_set");
        }
    }
    // inbound_block_content_is_bound relies on these two checks running for
    // exactly the values is_canonical_digest_hex accepts.
    if is_canonical_digest_hex(&block.hash)
        && protocol_block_hash(&block.header, chain_id).as_deref() != Some(block.hash.as_str())
    {
        return Err("block_hash_mismatch");
    }
    if is_canonical_digest_hex(&block.header.merkle_root)
        && compute_merkle_root(&block.transactions) != block.header.merkle_root
    {
        return Err("merkle_root_mismatch");
    }
    Ok(())
}

#[cfg(test)]
mod protocol_block_hash_tests {
    use super::*;

    fn sample_header(version: u32) -> BlockHeader {
        BlockHeader {
            version,
            parents: vec!["11".repeat(32)],
            timestamp: 1_700_000_000,
            difficulty: 42,
            nonce: 7,
            merkle_root: compute_merkle_root(&[]),
            state_root: "22".repeat(32),
            blue_score: 1,
            height: 1,
        }
    }

    #[test]
    fn protocol_hash_dispatches_legacy_v1_and_chain_bound_v2() {
        let chain_id = "pulsedag-private-v2.4.0";
        let v1 = sample_header(BLOCK_HEADER_VERSION_V1);
        assert_eq!(
            protocol_block_hash(&v1, chain_id),
            Some(compute_block_hash(&v1))
        );

        let v2 = sample_header(BLOCK_HEADER_VERSION_V2);
        let expected_v2 = compute_block_hash_v2(&v2, chain_id).unwrap();
        assert_eq!(
            protocol_block_hash(&v2, chain_id).as_deref(),
            Some(expected_v2.as_str())
        );
        assert_ne!(compute_block_hash(&v2), expected_v2);
    }

    #[test]
    fn inbound_v2_block_shape_uses_chain_bound_hash() {
        let chain_id = "pulsedag-private-v2.4.0";
        let header = sample_header(BLOCK_HEADER_VERSION_V2);
        let block = Block {
            hash: compute_block_hash_v2(&header, chain_id).unwrap(),
            header,
            transactions: vec![],
        };

        assert_eq!(validate_inbound_block_shape(&block, chain_id), Ok(()));
        assert_eq!(
            validate_inbound_block_shape(&block, "pulsedag-other-chain"),
            Err("block_hash_mismatch")
        );
    }

    #[test]
    fn unknown_header_version_fails_closed() {
        let header = sample_header(99);
        assert_eq!(
            protocol_block_hash(&header, "pulsedag-private-v2.4.0"),
            None
        );
    }
}

fn validate_block_announcement_hash(hash: &str) -> bool {
    !hash.trim().is_empty() && hash.len() <= 128
}

fn validate_header_announcement(header: &BlockHeaderAnnouncement) -> bool {
    validate_block_announcement_hash(&header.hash)
        && header.header.height > 0
        && !header.header.parents.is_empty()
        && {
            let mut parents = HashSet::new();
            header
                .header
                .parents
                .iter()
                .all(|parent| !parent.is_empty() && parents.insert(parent))
        }
}

fn sort_headers_parents_first(headers: &mut [BlockHeaderAnnouncement]) {
    let heights = headers
        .iter()
        .map(|header| (header.hash.clone(), header.header.height))
        .collect::<HashMap<_, _>>();
    headers.sort_by(|a, b| {
        let a_depends_on_b = a.header.parents.iter().any(|parent| parent == &b.hash);
        let b_depends_on_a = b.header.parents.iter().any(|parent| parent == &a.hash);
        match (a_depends_on_b, b_depends_on_a) {
            (true, false) => std::cmp::Ordering::Greater,
            (false, true) => std::cmp::Ordering::Less,
            _ => a
                .header
                .height
                .cmp(&b.header.height)
                .then_with(|| heights.get(&a.hash).cmp(&heights.get(&b.hash)))
                .then_with(|| a.hash.cmp(&b.hash)),
        }
    });
}

fn encode_network_message_for_transport(
    inner: &Arc<Mutex<InnerState>>,
    message: &NetworkMessage,
) -> Result<Vec<u8>, serde_json::Error> {
    if matches!(
        message,
        NetworkMessage::GetTips { .. } | NetworkMessage::Tips { .. }
    ) {
        let guard = inner
            .lock()
            .map_err(|_| <serde_json::Error as serde::ser::Error>::custom("p2p lock poisoned"))?;
        return guard
            .protocol_capability_transport
            .encode_tip_message(message)
            .map_err(|error| {
                <serde_json::Error as serde::ser::Error>::custom(format!(
                    "protocol capability transport encode failed: {error:?}"
                ))
            });
    }
    serde_json::to_vec(message)
}

fn decode_network_message_for_transport(
    bytes: &[u8],
    source_peer: Option<&str>,
    expected_chain_id: &str,
    inner: &Arc<Mutex<InnerState>>,
) -> Result<NetworkMessage, String> {
    let legacy_message =
        serde_json::from_slice::<NetworkMessage>(bytes).map_err(|error| error.to_string())?;

    // Preserve the existing chain-mismatch accounting/reputation path. A
    // cross-chain message is never eligible to mutate capability state.
    if legacy_message.chain_id() != expected_chain_id {
        return Ok(legacy_message);
    }

    if let Some(peer_id) = source_peer {
        let mut guard = inner.lock().map_err(|_| "p2p lock poisoned".to_string())?;
        if guard
            .protocol_capability_transport
            .local_capabilities()
            .is_some()
        {
            let was_protocol_authorized = protocol_sync_peer_is_authorized(&guard, peer_id);
            let decoded = guard
                .protocol_capability_transport
                .decode_from_peer(peer_id, bytes)
                .map_err(|error| {
                    format!("protocol capability transport decode failed: {error:?}")
                })?;
            if was_protocol_authorized && !protocol_sync_peer_is_authorized(&guard, peer_id) {
                guard.compact_relay_runtime.peer_disconnected(peer_id);
            }
            return Ok(decoded.message);
        }
    }
    Ok(legacy_message)
}

/// Whether the bounded inbound queue has room for this block's event. Checked
/// before the block is recorded as seen or charged to the unique-block
/// budget, so a refused block can still be delivered by a later copy or a
/// GetBlock response.
fn inbound_queue_admits_block(guard: &mut InnerState, block: &Block) -> bool {
    let Some(account) = guard.inbound_queue_account.as_ref() else {
        return true;
    };
    let weight = inbound_bounds::inbound_block_event_weight(block);
    if account.has_room_for(weight) {
        return true;
    }
    account.note_shed(weight);
    note_drop_reason(guard, "inbound_queue_full".into());
    false
}

/// Access to the real inbound dispatch path for fuzzing (ENG-02, #1622).
///
/// Compiled only for tests and with `--cfg fuzzing` (set by cargo-fuzz), so
/// it is never part of a production build. It drives
/// `dispatch_network_message_with_transport_peer` against a fresh
/// `InnerState` and reports what the call changed.
#[cfg(any(test, fuzzing))]
pub mod fuzz_dispatch {
    use super::*;

    /// Observable effect of dispatching one wire message.
    ///
    /// Identity state (known block hashes, seen message ids) is compared as
    /// exact sets, so replacing entries without changing the count is
    /// visible. Telemetry counters and peer scores are deliberately not part
    /// of it: they legitimately move on rejected messages.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct DispatchObservation {
        /// The bytes failed to decode for this transport.
        pub decode_failed: bool,
        /// The message decoded but was dropped for its chain id.
        pub chain_rejected: bool,
        /// Inbound events emitted to the daemon.
        pub events: usize,
        /// Bounded inbound queue right after dispatch, before draining.
        pub queued_events_after: usize,
        pub queued_weight_after: usize,
        /// Queue accounting once every emitted event was received.
        pub queued_events_drained: usize,
        pub queued_weight_drained: usize,
        pub known_blocks_before: HashSet<String>,
        pub known_blocks_after: HashSet<String>,
        pub seen_ids_before: HashSet<String>,
        pub seen_ids_after: HashSet<String>,
    }

    /// A fresh inbound state plus the daemon-side event receiver.
    pub struct DispatchHarness {
        inner: Arc<Mutex<InnerState>>,
        inbound_tx: InboundSender,
        inbound_rx: InboundReceiver,
    }

    impl Default for DispatchHarness {
        fn default() -> Self {
            // The bounded inbound queue, wired to the state as the swarm
            // runtime wires it, so dispatch sees the same admission checks.
            let (inbound_tx, inbound_rx) = crate::inbound_channel();
            let inner = InnerState {
                inbound_queue_account: Some(Arc::clone(inbound_tx.account())),
                ..InnerState::default()
            };
            Self {
                inner: Arc::new(Mutex::new(inner)),
                inbound_tx,
                inbound_rx,
            }
        }
    }

    struct Snapshot {
        decode_failed: usize,
        chain_mismatch: usize,
        known_blocks: HashSet<String>,
        seen_ids: HashSet<String>,
    }

    impl DispatchHarness {
        /// Dispatch `bytes` as received from `source` via `transport`.
        pub fn dispatch(
            &mut self,
            expected_chain_id: &str,
            bytes: &[u8],
            source: Option<&str>,
            transport: Option<&str>,
        ) -> DispatchObservation {
            let before = self.snapshot();
            dispatch_network_message_with_transport_peer(
                expected_chain_id,
                bytes,
                source,
                transport,
                &self.inner,
                &self.inbound_tx,
            );
            let after = self.snapshot();
            let queued = self.inbound_tx.account().status();
            let mut events = 0;
            while self.inbound_rx.try_recv().is_ok() {
                events += 1;
            }
            let drained = self.inbound_tx.account().status();
            DispatchObservation {
                decode_failed: after.decode_failed > before.decode_failed,
                chain_rejected: after.chain_mismatch > before.chain_mismatch,
                events,
                queued_events_after: queued.queued_events,
                queued_weight_after: queued.queued_weight,
                queued_events_drained: drained.queued_events,
                queued_weight_drained: drained.queued_weight,
                known_blocks_before: before.known_blocks,
                known_blocks_after: after.known_blocks,
                seen_ids_before: before.seen_ids,
                seen_ids_after: after.seen_ids,
            }
        }

        fn snapshot(&self) -> Snapshot {
            let guard = self.inner.lock().expect("dispatch harness state");
            Snapshot {
                decode_failed: guard.inbound_decode_failed,
                chain_mismatch: guard.inbound_chain_mismatch_dropped,
                known_blocks: guard.known_block_hashes.clone(),
                seen_ids: guard.seen_message_ids.clone(),
            }
        }
    }

    /// Structurally valid wire messages for `chain_id`, one per inbound
    /// kind, used as mutation seeds.
    pub fn seed_messages(chain_id: &str) -> Vec<Vec<u8>> {
        let genesis = pulsedag_core::genesis::init_chain_state(chain_id.to_string());
        let block = genesis
            .dag
            .blocks
            .get(&genesis.dag.genesis_hash)
            .cloned()
            .expect("genesis block");
        let hash = "ab".repeat(32);
        let transaction = pulsedag_core::types::Transaction {
            txid: "cd".repeat(32),
            version: 1,
            inputs: Vec::new(),
            outputs: vec![pulsedag_core::types::TxOutput {
                address: "pulsedag-fuzz-address".into(),
                amount: 1,
            }],
            fee: 0,
            nonce: 0,
        };
        let messages = [
            serde_json::json!({"type": "NewBlock", "chain_id": chain_id, "block": block}),
            serde_json::json!({"type": "Block", "chain_id": chain_id, "block": block}),
            serde_json::json!({"type": "BlockAnnounce", "chain_id": chain_id, "hash": hash}),
            serde_json::json!({"type": "NewBlockHash", "chain_id": chain_id, "hash": hash}),
            serde_json::json!({"type": "InvBlock", "chain_id": chain_id, "hashes": [hash, "cd".repeat(32)]}),
            serde_json::json!({"type": "GetTips", "chain_id": chain_id, "inventory": null}),
            serde_json::json!({"type": "Tips", "chain_id": chain_id, "tips": [hash], "inventory": null}),
            serde_json::json!({"type": "GetBlockHeaders", "chain_id": chain_id, "hashes": [hash]}),
            serde_json::json!({"type": "GetHeaders", "chain_id": chain_id, "locator": [hash], "stop_hash": null, "limit": 16}),
            serde_json::json!({"type": "GetBlock", "chain_id": chain_id, "hash": hash, "request_id": "r1",
                "requesting_peer_id": "peerA", "requested_peer_id": null, "request_kind": "generic"}),
            serde_json::json!({"type": "BlockData", "chain_id": chain_id, "block": block, "request_id": "r1",
                "request_hash": block.hash}),
            serde_json::json!({"type": "BlockData", "chain_id": chain_id, "block": null, "request_id": "r2",
                "request_hash": hash}),
            serde_json::json!({"type": "Headers", "chain_id": chain_id,
                "headers": [{"hash": block.hash, "header": block.header}]}),
            serde_json::json!({"type": "BlockHeaders", "chain_id": chain_id,
                "headers": [{"hash": block.hash, "header": block.header}]}),
            serde_json::json!({"type": "NewTransaction", "chain_id": chain_id,
                "transaction": block.transactions.first().cloned().unwrap_or_else(|| transaction.clone())}),
            serde_json::json!({"type": "Reject", "chain_id": chain_id, "reason": "x"}),
            serde_json::json!({"type": "Error", "chain_id": chain_id, "message": "x"}),
        ];
        messages
            .iter()
            .map(|message| serde_json::to_vec(message).expect("seed json"))
            .collect()
    }

    /// Invariants that must hold for every dispatched message.
    pub fn check_invariants(observation: &DispatchObservation) {
        assert!(
            observation.events <= 1,
            "one wire message emitted {} inbound events",
            observation.events
        );
        // Bounded inbound queue (#1689): within its caps after dispatch, and
        // the accounting is released exactly once the events are received.
        assert!(
            observation.queued_events_after <= crate::inbound_bounds::MAX_INBOUND_QUEUED_EVENTS
        );
        assert!(
            observation.queued_weight_after <= crate::inbound_bounds::MAX_INBOUND_QUEUED_WEIGHT
        );
        assert_eq!(
            observation.queued_events_after, observation.events,
            "queued event count disagrees with the events emitted"
        );
        assert_eq!(
            (
                observation.queued_events_drained,
                observation.queued_weight_drained
            ),
            (0, 0),
            "queue accounting not released after draining"
        );
        assert!(
            observation
                .known_blocks_before
                .is_subset(&observation.known_blocks_after),
            "dispatch removed or replaced known blocks"
        );
        if observation.decode_failed || observation.chain_rejected {
            assert_eq!(observation.events, 0, "a rejected message emitted an event");
            assert!(
                observation.known_blocks_after == observation.known_blocks_before,
                "a rejected message changed known blocks"
            );
            assert!(
                observation.seen_ids_after == observation.seen_ids_before,
                "a rejected message changed seen message ids"
            );
        }
    }

    /// A well-formed message bound to another chain must decode, then be
    /// rejected for its chain without touching identity state.
    pub fn check_foreign_chain(observation: &DispatchObservation) {
        assert!(
            !observation.decode_failed,
            "foreign-chain seed failed to decode instead of being rejected for its chain"
        );
        assert!(
            observation.chain_rejected,
            "foreign-chain message was not rejected for its chain"
        );
        check_invariants(observation);
    }
}

fn dispatch_network_message(
    expected_chain_id: &str,
    bytes: &[u8],
    source_peer: Option<&str>,
    inner: &Arc<Mutex<InnerState>>,
    inbound_tx: &InboundSender,
) {
    dispatch_network_message_with_transport_peer(
        expected_chain_id,
        bytes,
        source_peer,
        source_peer,
        inner,
        inbound_tx,
    );
}

fn dispatch_network_message_with_transport_peer(
    expected_chain_id: &str,
    bytes: &[u8],
    source_peer: Option<&str>,
    transport_peer: Option<&str>,
    inner: &Arc<Mutex<InnerState>>,
    inbound_tx: &InboundSender,
) {
    // Capability negotiation must never be inherited from a forwarded gossipsub
    // author. Only a directly authored carrier (signed author == transport peer),
    // or a non-gossipsub call with no distinct transport identity, may mutate the
    // protocol capability session. Forwarded carriers are still decoded as their
    // legacy message and remain subject to both author and transport rate limits.
    let capability_peer = match (source_peer, transport_peer) {
        (Some(source), Some(transport)) if source == transport => Some(source),
        (Some(source), None) => Some(source),
        _ => None,
    };
    // Refuse a message above the size limit of its kind before decoding it
    // (#1683 follow-up): only block-carrying variants may use the raised
    // transport ceiling.
    if !inbound_message_size_allowed(bytes) {
        if let Ok(mut guard) = inner.lock() {
            guard.inbound_oversized_rejected_total =
                guard.inbound_oversized_rejected_total.saturating_add(1);
            note_drop_reason(&mut guard, "oversized_for_message_kind".into());
            if let Some(peer) = source_peer.or(transport_peer) {
                score_peer_message_outcome(
                    &mut guard,
                    peer,
                    PeerMessageOutcome::Malformed,
                    now_unix(),
                );
                refresh_connected_peers_from_health(&mut guard);
                persist_peer_state_if_configured(&guard);
            }
        }
        return;
    }
    let parsed =
        decode_network_message_for_transport(bytes, capability_peer, expected_chain_id, inner);
    // Gossipsub can forward a message authored by one peer through a different
    // directly connected neighbour. Keep author accounting/reputation separate
    // from the transport neighbour, while enforcing a rate budget on both
    // identities so rotating signed authors cannot bypass one connection's
    // aggregate inbound allowance.
    let source_peer = source_peer.or(transport_peer);
    let msg = match parsed {
        Ok(v) => v,
        Err(_) => {
            if let Ok(mut guard) = inner.lock() {
                guard.inbound_decode_failed += 1;
                note_drop_reason(&mut guard, "decode_failed".into());
                if let Some(peer) = source_peer {
                    score_peer_message_outcome(
                        &mut guard,
                        peer,
                        PeerMessageOutcome::Malformed,
                        now_unix(),
                    );
                    refresh_connected_peers_from_health(&mut guard);
                    persist_peer_state_if_configured(&guard);
                }
            }
            return;
        }
    };

    let msg_class = classify_network_message(&msg);
    let msg_kind = msg.kind();
    let requested_blockdata = match &msg {
        NetworkMessage::BlockData { request_hash, .. } => Some(request_hash.is_some()),
        _ => None,
    };

    if let Ok(mut guard) = inner.lock() {
        let now = now_unix();
        if !admit_peer_inbound_message(
            &mut guard,
            source_peer,
            now,
            msg_class,
            msg_kind,
            requested_blockdata,
        ) {
            note_drop_reason(&mut guard, "peer_inbound_rate_limited".into());
            refresh_connected_peers_from_health(&mut guard);
            persist_peer_state_if_configured(&guard);
            return;
        }

        let distinct_transport_peer =
            transport_peer.filter(|transport| source_peer != Some(*transport));
        if !admit_peer_inbound_message(
            &mut guard,
            distinct_transport_peer,
            now,
            msg_class,
            msg_kind,
            requested_blockdata,
        ) {
            note_drop_reason(&mut guard, "transport_peer_inbound_rate_limited".into());
            refresh_connected_peers_from_health(&mut guard);
            persist_peer_state_if_configured(&guard);
            return;
        }
    }

    // Never dispatch unauthenticated legacy GetBlock/BlockData gossip as
    // authoritative recovery traffic in a future direct-Noise-enabled mode.
    // Keep inbound rate limiting above this guard for prefilter accounting.
    if reject_legacy_getblock_gossip_when_direct_enabled(
        DIRECT_GETBLOCK_LIVE_REQUESTS_ENABLED,
        &msg,
    ) {
        if let Ok(mut guard) = inner.lock() {
            note_drop_reason(
                &mut guard,
                "direct_getblock_legacy_gossip_ingress_rejected".into(),
            );
        }
        return;
    }

    match msg {
        NetworkMessage::NewTransaction {
            chain_id,
            transaction,
        } => {
            if chain_id != expected_chain_id {
                if let Ok(mut guard) = inner.lock() {
                    guard.inbound_chain_mismatch_dropped += 1;
                    note_drop_reason(&mut guard, "chain_mismatch_tx".into());
                    if let Some(peer) = source_peer {
                        score_peer_message_outcome(
                            &mut guard,
                            peer,
                            PeerMessageOutcome::ChainMismatch,
                            now_unix(),
                        );
                        refresh_connected_peers_from_health(&mut guard);
                        persist_peer_state_if_configured(&guard);
                    }
                }
                return;
            }
            if bytes.len() > MAX_TX_MESSAGE_BYTES {
                if let Ok(mut guard) = inner.lock() {
                    guard.tx_inbound_received = guard.tx_inbound_received.saturating_add(1);
                    guard.tx_inbound_invalid = guard.tx_inbound_invalid.saturating_add(1);
                    note_drop_reason(&mut guard, "tx_message_too_large".into());
                    if let Some(peer) = source_peer {
                        score_peer_message_outcome(
                            &mut guard,
                            peer,
                            PeerMessageOutcome::Malformed,
                            now_unix(),
                        );
                        refresh_connected_peers_from_health(&mut guard);
                        persist_peer_state_if_configured(&guard);
                    }
                }
                return;
            }
            let id = message_id_for_tx(&transaction);
            if let Ok(mut guard) = inner.lock() {
                guard.tx_inbound_received = guard.tx_inbound_received.saturating_add(1);
                if !admit_inbound_tx_rate(&mut guard, now_unix()) {
                    guard.tx_inbound_invalid = guard.tx_inbound_invalid.saturating_add(1);
                    note_drop_reason(&mut guard, "tx_inbound_rate_limited".into());
                    return;
                }
                if !mark_inbound_tx_seen(
                    &mut guard,
                    id,
                    transaction.txid.clone(),
                    source_peer,
                    now_unix(),
                ) {
                    guard.inbound_duplicates_suppressed += 1;
                    guard.tx_inbound_duplicate = guard.tx_inbound_duplicate.saturating_add(1);
                    note_drop_reason(&mut guard, "duplicate_tx".into());
                    return;
                }
                guard.inbound_messages += 1;
                guard.tx_inbound_accepted = guard.tx_inbound_accepted.saturating_add(1);
                guard.last_message_kind = Some("tx-inbound".into());
                if let Some(peer) = source_peer {
                    score_peer_message_outcome(
                        &mut guard,
                        peer,
                        PeerMessageOutcome::ValidRelay,
                        now_unix(),
                    );
                }
            }
            let _ = inbound_tx.send(InboundEvent::Transaction(transaction));
        }
        NetworkMessage::NewBlock { chain_id, block }
        | NetworkMessage::Block { chain_id, block } => {
            if chain_id != expected_chain_id {
                if let Ok(mut guard) = inner.lock() {
                    guard.inbound_chain_mismatch_dropped += 1;
                    note_drop_reason(&mut guard, "chain_mismatch_block".into());
                    if let Some(peer) = source_peer {
                        score_peer_message_outcome(
                            &mut guard,
                            peer,
                            PeerMessageOutcome::ChainMismatch,
                            now_unix(),
                        );
                        refresh_connected_peers_from_health(&mut guard);
                        persist_peer_state_if_configured(&guard);
                    }
                }
                return;
            }
            if let Err(reason) = validate_inbound_block_shape(&block, &chain_id) {
                record_invalid_inbound_block(inner, source_peer, format!("invalid_block_{reason}"));
                return;
            }
            let id = message_id_for_block(&block);
            if let Ok(mut guard) = inner.lock() {
                guard.blocks_received = guard.blocks_received.saturating_add(1);
                let now = now_unix();
                if !inbound_block_recently_seen(&guard, &id, now)
                    && !inbound_queue_admits_block(&mut guard, &block)
                {
                    return;
                }
                if !inbound_block_recently_seen(&guard, &id, now)
                    && !admit_inbound_unique_block(&mut guard, now)
                {
                    return;
                }
                if !mark_inbound_block_seen(
                    &mut guard,
                    id,
                    block.hash.clone(),
                    source_peer,
                    now_unix(),
                ) {
                    guard.inbound_duplicates_suppressed += 1;
                    guard.duplicate_blocks_received =
                        guard.duplicate_blocks_received.saturating_add(1);
                    note_drop_reason(&mut guard, "duplicate_block".into());
                    return;
                }
                guard.inbound_messages += 1;
                guard.last_message_kind = Some("block-inbound".into());
                if let Some(peer) = source_peer {
                    score_peer_message_outcome(
                        &mut guard,
                        peer,
                        PeerMessageOutcome::ValidRelay,
                        now_unix(),
                    );
                }
            }
            let direct_peer = transport_peer.or(source_peer);
            let _ = inbound_tx.send(InboundEvent::Block {
                peer_id: direct_peer.map(str::to_string),
                block,
            });
        }
        NetworkMessage::BlockAnnounce { chain_id, hash }
        | NetworkMessage::NewBlockHash { chain_id, hash } => {
            if chain_id != expected_chain_id {
                if let Ok(mut guard) = inner.lock() {
                    guard.inbound_chain_mismatch_dropped += 1;
                    note_drop_reason(&mut guard, "chain_mismatch_block_announce".into());
                    if let Some(peer) = source_peer {
                        score_peer_message_outcome(
                            &mut guard,
                            peer,
                            PeerMessageOutcome::ChainMismatch,
                            now_unix(),
                        );
                        refresh_connected_peers_from_health(&mut guard);
                        persist_peer_state_if_configured(&guard);
                    }
                }
                return;
            }
            if !validate_block_announcement_hash(&hash) {
                if let Ok(mut guard) = inner.lock() {
                    guard.invalid_blocks_received = guard.invalid_blocks_received.saturating_add(1);
                    note_drop_reason(&mut guard, "invalid_block_announce_hash".into());
                    if let Some(peer) = source_peer {
                        score_peer_message_outcome(
                            &mut guard,
                            peer,
                            PeerMessageOutcome::InvalidAnnouncement,
                            now_unix(),
                        );
                        refresh_connected_peers_from_health(&mut guard);
                        persist_peer_state_if_configured(&guard);
                    }
                }
                return;
            }
            let id = format!("block-announce:{}", hash);
            if let Ok(mut guard) = inner.lock() {
                if !mark_inbound_id_seen(&mut guard, id, now_unix()) {
                    guard.inbound_duplicates_suppressed += 1;
                    guard.duplicate_blocks_received =
                        guard.duplicate_blocks_received.saturating_add(1);
                    note_drop_reason(&mut guard, "duplicate_block_announce".into());
                    return;
                }
                guard.inbound_messages += 1;
                guard.last_message_kind = Some("block-announce".into());
                if let Some(peer) = source_peer {
                    score_peer_message_outcome(
                        &mut guard,
                        peer,
                        PeerMessageOutcome::ValidRelay,
                        now_unix(),
                    );
                }
            }
            let _ = inbound_tx.send(InboundEvent::BlockAnnouncement { hash });
        }
        NetworkMessage::InvBlock { chain_id, hashes } => {
            if chain_id != expected_chain_id {
                if let Ok(mut guard) = inner.lock() {
                    guard.inbound_chain_mismatch_dropped += 1;
                    note_drop_reason(&mut guard, "chain_mismatch_inv_block".into());
                    if let Some(peer) = source_peer {
                        score_peer_message_outcome(
                            &mut guard,
                            peer,
                            PeerMessageOutcome::ChainMismatch,
                            now_unix(),
                        );
                        refresh_connected_peers_from_health(&mut guard);
                        persist_peer_state_if_configured(&guard);
                    }
                }
                return;
            }
            let oversized = hashes.len() > MAX_INV_BLOCK_HASHES;
            let capped_hashes = hashes
                .into_iter()
                .take(MAX_INV_BLOCK_HASHES)
                .collect::<Vec<_>>();
            let mut requested = Vec::new();
            if let Ok(mut guard) = inner.lock() {
                guard.inv_blocks_received = guard.inv_blocks_received.saturating_add(1);
                guard.inbound_messages += 1;
                guard.last_message_kind = Some("inv-block".into());
                if oversized {
                    note_drop_reason(&mut guard, "inv_block_oversized_capped".into());
                }
                for hash in capped_hashes {
                    let id = format!("block-inv:{}", hash);
                    let known = guard.known_block_hashes.contains(&hash)
                        || guard
                            .inbound_seen_cache
                            .values()
                            .any(|entry| entry.block_hash.as_deref() == Some(hash.as_str()))
                        || guard.inbound_seen_at_unix.contains_key(&id);
                    if known {
                        guard.inv_hashes_known = guard.inv_hashes_known.saturating_add(1);
                        guard.inbound_duplicates_suppressed =
                            guard.inbound_duplicates_suppressed.saturating_add(1);
                        continue;
                    }
                    if requested.len() >= MAX_INV_BLOCK_REQUEST_FANOUT {
                        note_drop_reason(&mut guard, "inv_block_request_fanout_capped".into());
                        continue;
                    }
                    if mark_inbound_block_seen(
                        &mut guard,
                        id,
                        hash.clone(),
                        source_peer,
                        now_unix(),
                    ) {
                        guard.inv_hashes_requested = guard.inv_hashes_requested.saturating_add(1);
                        requested.push(hash);
                    } else {
                        guard.inv_hashes_known = guard.inv_hashes_known.saturating_add(1);
                        guard.inbound_duplicates_suppressed =
                            guard.inbound_duplicates_suppressed.saturating_add(1);
                    }
                }
                if let Some(peer) = source_peer {
                    score_peer_message_outcome(
                        &mut guard,
                        peer,
                        PeerMessageOutcome::ValidRelay,
                        now_unix(),
                    );
                }
                // Queue while still holding the lock, and undo the seen marks
                // if the queue refuses the event: otherwise these hashes would
                // stay known although the daemon never got the chance to
                // request them.
                if !requested.is_empty() {
                    if let Err(InboundSendError::QueueFull) =
                        inbound_tx.send(InboundEvent::BlockInventory {
                            hashes: requested.clone(),
                        })
                    {
                        unmark_refused_inventory(&mut guard, &requested);
                    }
                }
            }
        }
        NetworkMessage::GetHeaders {
            chain_id,
            locator,
            stop_hash,
            limit,
            request_id,
            requested_peer_id,
        } => {
            if chain_id != expected_chain_id {
                if let Ok(mut guard) = inner.lock() {
                    guard.inbound_chain_mismatch_dropped += 1;
                    note_drop_reason(&mut guard, "chain_mismatch_get_headers".into());
                    if let Some(peer) = source_peer {
                        score_peer_message_outcome(
                            &mut guard,
                            peer,
                            PeerMessageOutcome::ChainMismatch,
                            now_unix(),
                        );
                        refresh_connected_peers_from_health(&mut guard);
                        persist_peer_state_if_configured(&guard);
                    }
                }
                return;
            }
            if requested_peer_id.is_some() && request_id.is_none() {
                return;
            }
            if requested_peer_id.as_ref().is_some_and(|requested| {
                inner
                    .lock()
                    .map(|guard| requested != &guard.peer_id)
                    .unwrap_or(true)
            }) {
                return;
            }
            if let Ok(mut guard) = inner.lock() {
                guard.inbound_messages += 1;
                guard.header_requests_received = guard.header_requests_received.saturating_add(1);
                guard.last_message_kind = Some("get-headers".into());
                if let Some(peer) = source_peer {
                    score_peer_message_outcome(
                        &mut guard,
                        peer,
                        PeerMessageOutcome::ValidRelay,
                        now_unix(),
                    );
                }
            }
            let _ = inbound_tx.send(InboundEvent::GetHeaders {
                peer_id: source_peer.map(ToOwned::to_owned),
                request_id,
                locator,
                stop_hash,
                limit,
            });
        }
        NetworkMessage::Headers {
            chain_id,
            headers,
            request_id,
            requested_peer_id,
        } => {
            if chain_id != expected_chain_id {
                if let Ok(mut guard) = inner.lock() {
                    guard.inbound_chain_mismatch_dropped += 1;
                    note_drop_reason(&mut guard, "chain_mismatch_headers".into());
                    if let Some(peer) = source_peer {
                        score_peer_message_outcome(
                            &mut guard,
                            peer,
                            PeerMessageOutcome::ChainMismatch,
                            now_unix(),
                        );
                        refresh_connected_peers_from_health(&mut guard);
                        persist_peer_state_if_configured(&guard);
                    }
                }
                return;
            }
            if requested_peer_id.is_some() && request_id.is_none() {
                return;
            }
            if requested_peer_id.as_ref().is_some_and(|requested| {
                inner
                    .lock()
                    .map(|guard| requested != &guard.peer_id)
                    .unwrap_or(true)
            }) {
                return;
            }
            let mut accepted_headers = Vec::new();
            if let Ok(mut guard) = inner.lock() {
                guard.inbound_messages += 1;
                guard.headers_received =
                    guard.headers_received.saturating_add(headers.len() as u64);
                guard.last_message_kind = Some("headers".into());
                for item in headers {
                    if item.hash.is_empty()
                        || protocol_block_hash(&item.header, &chain_id).as_deref()
                            != Some(item.hash.as_str())
                    {
                        guard.invalid_blocks_received =
                            guard.invalid_blocks_received.saturating_add(1);
                        note_drop_reason(&mut guard, "invalid_header_hash".into());
                        if let Some(peer) = source_peer {
                            score_peer_message_outcome(
                                &mut guard,
                                peer,
                                PeerMessageOutcome::InvalidAnnouncement,
                                now_unix(),
                            );
                        }
                        continue;
                    }
                    guard.known_block_hashes.insert(item.hash.clone());
                    accepted_headers.push(item);
                }
                if !accepted_headers.is_empty() {
                    guard.dependency_fetches_scheduled = guard
                        .dependency_fetches_scheduled
                        .saturating_add(accepted_headers.len() as u64);
                }
                if let Some(peer) = source_peer {
                    score_peer_message_outcome(
                        &mut guard,
                        peer,
                        PeerMessageOutcome::ValidRelay,
                        now_unix(),
                    );
                }
            }
            if !accepted_headers.is_empty() {
                let _ = inbound_tx.send(InboundEvent::Headers {
                    peer_id: source_peer.map(ToOwned::to_owned),
                    request_id,
                    headers: accepted_headers,
                });
            }
        }
        NetworkMessage::GetTips {
            chain_id,
            inventory,
        } => {
            if chain_id != expected_chain_id {
                if let Ok(mut guard) = inner.lock() {
                    guard.inbound_chain_mismatch_dropped += 1;
                    note_drop_reason(&mut guard, "chain_mismatch_get_tips".into());
                    if let Some(peer) = source_peer {
                        score_peer_message_outcome(
                            &mut guard,
                            peer,
                            PeerMessageOutcome::ChainMismatch,
                            now_unix(),
                        );
                        refresh_connected_peers_from_health(&mut guard);
                        persist_peer_state_if_configured(&guard);
                    }
                }
                return;
            }
            if let Ok(mut guard) = inner.lock() {
                guard.inbound_messages += 1;
                guard.last_message_kind = Some("get-tips".into());
                if let Some(peer) = source_peer {
                    if let Some(inventory) = inventory {
                        note_remote_tip_inventory(
                            &mut guard,
                            peer,
                            inventory,
                            now_unix(),
                            "GetTips",
                        );
                    }
                    score_peer_message_outcome(
                        &mut guard,
                        peer,
                        PeerMessageOutcome::ValidRelay,
                        now_unix(),
                    );
                } else if inventory.is_some() {
                    *guard
                        .remote_tip_inventory_rejected_total
                        .entry("source_peer_unavailable".to_string())
                        .or_insert(0) += 1;
                }
            }
            let _ = inbound_tx.send(InboundEvent::GetTips);
        }
        NetworkMessage::Tips {
            chain_id,
            tips,
            inventory,
        } => {
            if chain_id != expected_chain_id {
                if let Ok(mut guard) = inner.lock() {
                    guard.inbound_chain_mismatch_dropped += 1;
                    note_drop_reason(&mut guard, "chain_mismatch_tips".into());
                    if let Some(peer) = source_peer {
                        score_peer_message_outcome(
                            &mut guard,
                            peer,
                            PeerMessageOutcome::ChainMismatch,
                            now_unix(),
                        );
                        refresh_connected_peers_from_health(&mut guard);
                        persist_peer_state_if_configured(&guard);
                    }
                }
                return;
            }
            if let Ok(mut guard) = inner.lock() {
                guard.inbound_messages += 1;
                guard.last_message_kind = Some("tips".into());
                if let Some(peer) = source_peer {
                    if let Some(inventory) = inventory {
                        note_remote_tip_inventory(&mut guard, peer, inventory, now_unix(), "Tips");
                    }
                    score_peer_message_outcome(
                        &mut guard,
                        peer,
                        PeerMessageOutcome::ValidRelay,
                        now_unix(),
                    );
                } else if inventory.is_some() {
                    *guard
                        .remote_tip_inventory_rejected_total
                        .entry("source_peer_unavailable".to_string())
                        .or_insert(0) += 1;
                }
            }
            let _ = inbound_tx.send(InboundEvent::Tips { tips });
            match authorized_protocol_sync_from_tip(bytes, capability_peer, inner) {
                Ok(Some((peer_id, wire))) => {
                    if let Ok(mut guard) = inner.lock() {
                        guard.last_message_kind =
                            Some(format!("protocol-sync-inbound:{}", wire.kind()));
                    }
                    let _ = inbound_tx.send(InboundEvent::ProtocolSync { peer_id, wire });
                }
                Ok(None) => {}
                Err(error) => {
                    if let Ok(mut guard) = inner.lock() {
                        guard.inbound_decode_failed = guard.inbound_decode_failed.saturating_add(1);
                        note_drop_reason(&mut guard, "protocol_sync_decode_failed".into());
                        if let Some(peer) = source_peer {
                            score_peer_message_outcome(
                                &mut guard,
                                peer,
                                PeerMessageOutcome::Malformed,
                                now_unix(),
                            );
                            record_peer_error(
                                &mut guard,
                                peer,
                                "protocol_sync_decode_failed",
                                error,
                                now_unix(),
                            );
                            refresh_connected_peers_from_health(&mut guard);
                            persist_peer_state_if_configured(&guard);
                        }
                    }
                }
            }
            match authorized_fast_sync_from_tip(bytes, capability_peer, inner) {
                Ok(Some((peer_id, wire))) => {
                    if let Ok(mut guard) = inner.lock() {
                        guard.last_message_kind =
                            Some(format!("fast-sync-inbound:{}", wire.kind()));
                    }
                    let _ = inbound_tx.send(InboundEvent::FastSync { peer_id, wire });
                }
                Ok(None) => {}
                Err(error) => {
                    if let Ok(mut guard) = inner.lock() {
                        guard.inbound_decode_failed = guard.inbound_decode_failed.saturating_add(1);
                        note_drop_reason(&mut guard, "fast_sync_decode_failed".into());
                        if let Some(peer) = source_peer {
                            score_peer_message_outcome(
                                &mut guard,
                                peer,
                                PeerMessageOutcome::Malformed,
                                now_unix(),
                            );
                            record_peer_error(
                                &mut guard,
                                peer,
                                "fast_sync_decode_failed",
                                error,
                                now_unix(),
                            );
                            refresh_connected_peers_from_health(&mut guard);
                            persist_peer_state_if_configured(&guard);
                        }
                    }
                }
            }
            match authorized_compact_relay_from_tip(bytes, capability_peer, inner) {
                Ok(Some((peer_id, wire))) => {
                    if let Ok(mut guard) = inner.lock() {
                        guard.last_message_kind =
                            Some(format!("compact-relay-inbound:{}", wire.kind()));
                    }
                    let _ = inbound_tx.send(InboundEvent::CompactRelay { peer_id, wire });
                }
                Ok(None) => {}
                Err(error) => {
                    if let Ok(mut guard) = inner.lock() {
                        guard.inbound_decode_failed = guard.inbound_decode_failed.saturating_add(1);
                        note_drop_reason(&mut guard, "compact_relay_decode_failed".into());
                        if let Some(peer) = source_peer {
                            score_peer_message_outcome(
                                &mut guard,
                                peer,
                                PeerMessageOutcome::Malformed,
                                now_unix(),
                            );
                            record_peer_error(
                                &mut guard,
                                peer,
                                "compact_relay_decode_failed",
                                error,
                                now_unix(),
                            );
                            refresh_connected_peers_from_health(&mut guard);
                            persist_peer_state_if_configured(&guard);
                        }
                    }
                }
            }
        }

        NetworkMessage::GetBlockHeaders { chain_id, hashes } => {
            if chain_id != expected_chain_id {
                if let Ok(mut guard) = inner.lock() {
                    guard.inbound_chain_mismatch_dropped += 1;
                    note_drop_reason(&mut guard, "chain_mismatch_get_block_headers".into());
                    if let Some(peer) = source_peer {
                        score_peer_message_outcome(
                            &mut guard,
                            peer,
                            PeerMessageOutcome::ChainMismatch,
                            now_unix(),
                        );
                        refresh_connected_peers_from_health(&mut guard);
                        persist_peer_state_if_configured(&guard);
                    }
                }
                return;
            }
            let oversized = hashes.len() > MAX_INV_BLOCK_HASHES;
            let hashes = hashes
                .into_iter()
                .take(MAX_INV_BLOCK_HASHES)
                .filter(|hash| validate_block_announcement_hash(hash))
                .collect::<Vec<_>>();
            if let Ok(mut guard) = inner.lock() {
                guard.inbound_messages += 1;
                guard.block_headers_requested = guard
                    .block_headers_requested
                    .saturating_add(hashes.len() as u64);
                guard.last_message_kind = Some("get-block-headers".into());
                if oversized {
                    note_drop_reason(&mut guard, "get_block_headers_oversized_capped".into());
                }
                if let Some(peer) = source_peer {
                    score_peer_message_outcome(
                        &mut guard,
                        peer,
                        PeerMessageOutcome::ValidRelay,
                        now_unix(),
                    );
                }
            }
            let _ = inbound_tx.send(InboundEvent::GetBlockHeaders { hashes });
        }
        NetworkMessage::BlockHeaders { chain_id, headers } => {
            if chain_id != expected_chain_id {
                if let Ok(mut guard) = inner.lock() {
                    guard.inbound_chain_mismatch_dropped += 1;
                    note_drop_reason(&mut guard, "chain_mismatch_block_headers".into());
                    if let Some(peer) = source_peer {
                        score_peer_message_outcome(
                            &mut guard,
                            peer,
                            PeerMessageOutcome::ChainMismatch,
                            now_unix(),
                        );
                        refresh_connected_peers_from_health(&mut guard);
                        persist_peer_state_if_configured(&guard);
                    }
                }
                return;
            }
            let oversized = headers.len() > MAX_INV_BLOCK_REQUEST_FANOUT;
            let mut headers = headers
                .into_iter()
                .take(MAX_INV_BLOCK_REQUEST_FANOUT)
                .filter(validate_header_announcement)
                .collect::<Vec<_>>();
            sort_headers_parents_first(&mut headers);
            if let Ok(mut guard) = inner.lock() {
                guard.inbound_messages += 1;
                guard.block_header_batches_received =
                    guard.block_header_batches_received.saturating_add(1);
                guard.block_headers_received = guard
                    .block_headers_received
                    .saturating_add(headers.len() as u64);
                guard.last_message_kind = Some("block-headers".into());
                if oversized {
                    note_drop_reason(&mut guard, "block_headers_oversized_capped".into());
                }
                if let Some(peer) = source_peer {
                    score_peer_message_outcome(
                        &mut guard,
                        peer,
                        PeerMessageOutcome::ValidRelay,
                        now_unix(),
                    );
                }
            }
            let _ = inbound_tx.send(InboundEvent::BlockHeaders { headers });
        }
        NetworkMessage::GetBlock {
            chain_id,
            hash,
            request_id,
            requesting_peer_id: _,
            requested_peer_id,
            request_kind: _,
        } => {
            if chain_id != expected_chain_id {
                if let Ok(mut guard) = inner.lock() {
                    guard.inbound_chain_mismatch_dropped += 1;
                    note_drop_reason(&mut guard, "chain_mismatch_get_block".into());
                    if let Some(peer) = source_peer {
                        score_peer_message_outcome(
                            &mut guard,
                            peer,
                            PeerMessageOutcome::ChainMismatch,
                            now_unix(),
                        );
                        refresh_connected_peers_from_health(&mut guard);
                        persist_peer_state_if_configured(&guard);
                    }
                }
                return;
            }
            if let Ok(mut guard) = inner.lock() {
                guard.inbound_messages += 1;
                guard.blocks_requested = guard.blocks_requested.saturating_add(1);
                guard.last_message_kind = Some("get-block".into());
                if let Some(peer) = source_peer {
                    score_peer_message_outcome(
                        &mut guard,
                        peer,
                        PeerMessageOutcome::ValidRelay,
                        now_unix(),
                    );
                }
            }
            if requested_peer_id.is_none() && validate_block_announcement_hash(&hash) {
                // A broadcast request: any node may answer, and the answer can
                // cross this node on its way back (#1757).
                if let Ok(mut guard) = inner.lock() {
                    guard.transit_getblocks.record(
                        gossip_relay::TransitGetBlock::Hash(hash.clone()),
                        now_unix(),
                    );
                }
            }
            if requested_peer_id.as_ref().is_none_or(|peer| {
                inner
                    .lock()
                    .map(|guard| peer == &guard.peer_id)
                    .unwrap_or(false)
            }) {
                if let Ok(mut guard) = inner.lock() {
                    guard.getblock_requests_received_total =
                        guard.getblock_requests_received_total.saturating_add(1);
                    let direction = source_peer
                        .and_then(|peer| {
                            guard
                                .peer_connection_final_state
                                .get(peer)
                                .map(|s| s.direction.clone())
                        })
                        .unwrap_or_else(|| "unknown".to_string());
                    *guard
                        .getblock_requests_received_by_connection_direction
                        .entry(direction)
                        .or_default() += 1;
                }
                let _ = inbound_tx.send(InboundEvent::GetBlock { hash, request_id });
            } else if let (Some(request_id), Some(responder), Ok(mut guard)) =
                (request_id, requested_peer_id, inner.lock())
            {
                // Addressed to another peer: its answer may come back through
                // this node, which must then forward it (#1757).
                guard.transit_getblocks.record(
                    gossip_relay::TransitGetBlock::RequestId {
                        request_id,
                        hash,
                        responder,
                    },
                    now_unix(),
                );
            }
        }
        NetworkMessage::BlockData {
            chain_id,
            block,
            request_id,
            request_hash,
        } => {
            if chain_id != expected_chain_id {
                if let Ok(mut guard) = inner.lock() {
                    guard.inbound_chain_mismatch_dropped += 1;
                    note_drop_reason(&mut guard, "chain_mismatch_block_data".into());
                    if let Some(peer) = source_peer {
                        score_peer_message_outcome(
                            &mut guard,
                            peer,
                            PeerMessageOutcome::ChainMismatch,
                            now_unix(),
                        );
                        refresh_connected_peers_from_health(&mut guard);
                        persist_peer_state_if_configured(&guard);
                    }
                }
                return;
            }
            if let Some(block) = block {
                if let Err(reason) = validate_inbound_block_shape(&block, &chain_id) {
                    record_invalid_inbound_block(
                        inner,
                        source_peer,
                        format!("invalid_block_data_{reason}"),
                    );
                    return;
                }
                let id = message_id_for_block(&block);
                // The transit request this answer may belong to (#1757).
                // A peer-addressed answer must be one the requester accepts:
                // from the requested responder, with the requested hash.
                let transit_key = match (&request_id, &request_hash) {
                    (Some(request_id), Some(hash)) if hash == &block.hash => {
                        source_peer.map(|responder| gossip_relay::TransitGetBlock::RequestId {
                            request_id: request_id.clone(),
                            hash: hash.clone(),
                            responder: responder.to_string(),
                        })
                    }
                    (Some(_), _) => None,
                    (None, Some(hash)) if hash == &block.hash => {
                        Some(gossip_relay::TransitGetBlock::Hash(hash.clone()))
                    }
                    _ => None,
                }
                // Only content bound to its hash may consume a transit
                // request: a forged body would use up the single answer and
                // block the genuine one.
                .filter(|_| inbound_block_content_is_bound(&block, &chain_id));
                // Set when this answer is delivered only because of a generic
                // registration while the ordinary budget was exhausted.
                let mut exempt_saturated_delivery = false;
                if let Ok(mut guard) = inner.lock() {
                    guard.blocks_received = guard.blocks_received.saturating_add(1);
                    // The queue bound applies to every block, solicited or
                    // not, and is checked before a matching request is
                    // marked completed, so a refused response leaves its
                    // request open for a later copy.
                    if !inbound_block_recently_seen(&guard, &id, now_unix())
                        && !inbound_queue_admits_block(&mut guard, &block)
                    {
                        note_transit_answer(&mut guard, transit_key.as_ref());
                        return;
                    }
                    let mut correlated_request = false;
                    if let Some(request_id) = request_id.as_ref() {
                        let correlation = classify_block_data_correlation(
                            &guard,
                            request_id,
                            source_peer,
                            &block.hash,
                            request_hash.as_ref(),
                        );
                        if correlation != BlockDataCorrelation::Matches {
                            note_uncorrelated_block_data(&mut guard, correlation);
                            if correlation == BlockDataCorrelation::UnknownRequest {
                                note_transit_answer(&mut guard, transit_key.as_ref());
                            }
                            return;
                        }
                        if let Some(outstanding) =
                            guard.outstanding_getblock_requests.get_mut(request_id)
                        {
                            outstanding.completed = true;
                        }
                        correlated_request = true;
                        guard.getblock_responses_correlated_total =
                            guard.getblock_responses_correlated_total.saturating_add(1);
                        guard.peer_addressed_getblock_response_total = guard
                            .peer_addressed_getblock_response_total
                            .saturating_add(1);
                    } else if request_hash.as_ref() == Some(&block.hash) {
                        guard.generic_getblock_response_total =
                            guard.generic_getblock_response_total.saturating_add(1);
                    } else {
                        guard.unsolicited_blockdata_total =
                            guard.unsolicited_blockdata_total.saturating_add(1);
                    }
                    // Responses to our own requests bypass the budget: those
                    // correlated with an outstanding peer-addressed request,
                    // and generic responses for a hash we recently requested
                    // by broadcast. Other generic and unsolicited BlockData
                    // is sender-controlled and stays budgeted.
                    let now = now_unix();
                    // Read before admission, which may change the window.
                    let budget_exhausted = unique_block_budget_window_exhausted(&guard, now);
                    let requested_generic = !correlated_request
                        && request_hash.as_ref() == Some(&block.hash)
                        && generic_getblock_recently_requested(&guard, &block.hash, now)
                        && inbound_block_content_is_bound(&block, &chain_id);
                    if !correlated_request
                        && !requested_generic
                        && !inbound_block_recently_seen(&guard, &id, now)
                        && !admit_inbound_unique_block(&mut guard, now)
                    {
                        note_transit_answer(&mut guard, transit_key.as_ref());
                        return;
                    }
                    if requested_generic {
                        // One response satisfies the request; later copies
                        // from other peers are duplicates.
                        guard.generic_getblock_registrations.remove(&block.hash);
                        guard.generic_getblock_registrations_consumed_total = guard
                            .generic_getblock_registrations_consumed_total
                            .saturating_add(1);
                    }
                    let duplicate_block = !mark_inbound_block_seen(
                        &mut guard,
                        id,
                        block.hash.clone(),
                        source_peer,
                        now_unix(),
                    );
                    if duplicate_block {
                        guard.duplicate_blocks_received =
                            guard.duplicate_blocks_received.saturating_add(1);
                        if !correlated_request {
                            guard.inbound_duplicates_suppressed += 1;
                            note_drop_reason(&mut guard, "duplicate_block_data".into());
                            // Having the block ourselves does not mean the
                            // requester downstream got it.
                            note_transit_answer(&mut guard, transit_key.as_ref());
                            return;
                        }
                    }
                    exempt_saturated_delivery = requested_generic && budget_exhausted;
                    guard.inbound_messages += 1;
                    guard.last_message_kind = Some("block-data".into());
                    if let Some(peer) = source_peer {
                        let now = now_unix();
                        guard
                            .peer_book
                            .entry(peer.to_string())
                            .or_default()
                            .last_successful_block_unix = Some(now);
                        score_peer_message_outcome(
                            &mut guard,
                            peer,
                            PeerMessageOutcome::ValidRelay,
                            now,
                        );
                    }
                }
                let direct_peer = transport_peer.or(source_peer);
                let delivered = inbound_tx
                    .send(InboundEvent::Block {
                        peer_id: direct_peer.map(str::to_string),
                        block,
                    })
                    .is_ok();
                if !delivered {
                    // The admission check above raced with other senders.
                    if let Ok(mut guard) = inner.lock() {
                        note_transit_answer(&mut guard, transit_key.as_ref());
                    }
                }
                if delivered && exempt_saturated_delivery {
                    if let Ok(mut guard) = inner.lock() {
                        guard.generic_getblock_exempt_saturated_deliveries_total = guard
                            .generic_getblock_exempt_saturated_deliveries_total
                            .saturating_add(1);
                    }
                }
            } else {
                let mut deliver_missing = request_id.is_none();
                if let Some(request_id_ref) = request_id.as_ref() {
                    if let Ok(mut guard) = inner.lock() {
                        if let Some(outstanding) =
                            guard.outstanding_getblock_requests.get_mut(request_id_ref)
                        {
                            if outstanding.completed {
                                guard.duplicate_correlated_response_total =
                                    guard.duplicate_correlated_response_total.saturating_add(1);
                            } else if source_peer != Some(outstanding.target_peer_id.as_str()) {
                                guard.wrong_peer_response_total =
                                    guard.wrong_peer_response_total.saturating_add(1);
                            } else if request_hash.as_ref() != Some(&outstanding.block_hash) {
                                guard.wrong_hash_response_total =
                                    guard.wrong_hash_response_total.saturating_add(1);
                            } else {
                                outstanding.completed = true;
                                deliver_missing = true;
                                guard.getblock_responses_correlated_total =
                                    guard.getblock_responses_correlated_total.saturating_add(1);
                                guard.peer_addressed_getblock_response_total = guard
                                    .peer_addressed_getblock_response_total
                                    .saturating_add(1);
                            }
                        } else {
                            guard.unknown_request_response_total =
                                guard.unknown_request_response_total.saturating_add(1);
                        }
                    }
                }
                if deliver_missing {
                    if let Ok(mut guard) = inner.lock() {
                        guard.inbound_messages += 1;
                        guard.last_message_kind = Some("block-data-missing".into());
                    }
                    let _ = inbound_tx.send(InboundEvent::BlockDataMissing {
                        hash: request_hash,
                        peer_id: source_peer.map(str::to_string),
                        request_id,
                    });
                }
            }
        }
        NetworkMessage::Reject { chain_id, .. } | NetworkMessage::Error { chain_id, .. } => {
            if let Ok(mut guard) = inner.lock() {
                if chain_id == expected_chain_id {
                    guard.inbound_messages += 1;
                    guard.last_message_kind = Some("peer-reject-or-error".into());
                } else {
                    // Still ignored, but counted like every other kind's
                    // chain mismatch (no peer scoring change).
                    guard.inbound_chain_mismatch_dropped += 1;
                }
            }
        }
    }
}

fn fake_swarm_bootstrap_events(
    local_peer_id: PeerId,
    cfg: &Libp2pConfig,
    inner: &Arc<Mutex<InnerState>>,
    inbound_tx: &InboundSender,
) {
    note_swarm_event(inner, format!("swarm-created:{}", local_peer_id));
    let _ = inbound_tx.send(InboundEvent::PeerConnected(format!(
        "local:{}",
        local_peer_id
    )));
    note_swarm_event(inner, "listen-started");
    for addr in &cfg.bootstrap {
        let _ = inbound_tx.send(InboundEvent::PeerConnected(addr.clone()));
        note_swarm_event(inner, format!("bootstrap-seen:{}", addr));
        register_peer_result(inner, addr, true);
    }
    if let Ok(mut guard) = inner.lock() {
        guard.listening = vec![cfg.listen_addr.clone()];
        persist_peer_state_if_configured(&guard);
    }
}

async fn run_libp2p_runtime(
    cfg: Libp2pConfig,
    local_peer_id: PeerId,
    topics: Vec<gossipsub::IdentTopic>,
    inner: Arc<Mutex<InnerState>>,
    mut outbound_rx: mpsc::UnboundedReceiver<OutboundMessage>,
    inbound_tx: InboundSender,
) {
    fake_swarm_bootstrap_events(local_peer_id, &cfg, &inner, &inbound_tx);
    let mut outbound_queue = OutboundPriorityQueue::default();
    loop {
        tokio::select! {
            Some(msg) = outbound_rx.recv() => {
                enqueue_outbound_message(&inner, &mut outbound_queue, msg);
                drain_outbound_rx_to_priority_queue(&inner, &mut outbound_rx, &mut outbound_queue);
                while let Some(msg) = pop_outbound_message(&inner, &mut outbound_queue) {
                    let msg = match msg {
                        OutboundMessage::CompactRelayReconstructedBlock { peer_id, block } => {
                            if let Err(error) = dispatch_reconstructed_compact_block_v1(
                                &cfg.chain_id,
                                &peer_id,
                                block,
                                &inner,
                                &inbound_tx,
                            ) {
                                note_swarm_event(
                                    &inner,
                                    format!("compact-relay-reinject-failed:{peer_id}:{error}"),
                                );
                            }
                            continue;
                        }
                        OutboundMessage::CompactRelay {
                            peer_id,
                            wire: compact_relay,
                        } => {
                            let topic_name = format!("{}-sync", cfg.chain_id);
                            let payload_id = serde_json::to_string(&compact_relay)
                                .unwrap_or_else(|_| compact_relay.kind().to_string());
                            let message_id = format!(
                                "sync:compact-relay-v1:{peer_id}:{}:{payload_id}",
                                compact_relay.kind()
                            );
                            note_swarm_event(&inner, format!("publish-attempt:{topic_name}"));
                            record_publish(
                                &inner,
                                &topic_name,
                                "compact-relay-v1",
                                &message_id,
                            );
                            match encode_compact_relay_for_transport(
                                &inner,
                                &cfg.chain_id,
                                &peer_id,
                                &compact_relay,
                            ) {
                                Ok(bytes) => {
                                    dispatch_network_message(
                                        &cfg.chain_id,
                                        &bytes,
                                        None,
                                        &inner,
                                        &inbound_tx,
                                    );
                                }
                                Err(error) => {
                                    note_swarm_event(
                                        &inner,
                                        format!(
                                            "compact-relay-send-failed:{peer_id}:encode:{error}"
                                        ),
                                    );
                                    let _ = inbound_tx.send(
                                        InboundEvent::CompactRelaySendFailed {
                                            peer_id,
                                            wire: compact_relay,
                                            error: format!("encode:{error}"),
                                        },
                                    );
                                }
                            }
                            continue;
                        }
                        OutboundMessage::CompactRelayBlockBatch {
                            peer_ids,
                            wire,
                            fallback_block,
                        } => {
                            match prepare_automatic_compact_block_relay_v1(
                                &inner,
                                &cfg.chain_id,
                                &peer_ids,
                                &wire,
                                &fallback_block,
                            ) {
                                Ok(PreparedAutomaticBlockRelayV1::Compact(prepared)) => {
                                    for item in prepared {
                                        record_prepared_block_publish_v1(&inner, &item);
                                        dispatch_network_message(
                                            &cfg.chain_id,
                                            &item.bytes,
                                            None,
                                            &inner,
                                            &inbound_tx,
                                        );
                                    }
                                }
                                Ok(PreparedAutomaticBlockRelayV1::Full(item)) => {
                                    record_prepared_block_publish_v1(&inner, &item);
                                    dispatch_network_message(
                                        &cfg.chain_id,
                                        &item.bytes,
                                        None,
                                        &inner,
                                        &inbound_tx,
                                    );
                                }
                                Err(error) => {
                                    note_swarm_event(
                                        &inner,
                                        format!("compact-relay-auto-prepare-failed:{error}"),
                                    );
                                }
                            }
                            continue;
                        }
                        other => other,
                    };
                    let (wire, topic_name, message_kind, message_id) = match msg {
                    OutboundMessage::Transaction(tx) => {
                        let topic_name = format!("{}-txs", cfg.chain_id);
                        let wire = serde_json::to_vec(&NetworkMessage::NewTransaction {
                            chain_id: cfg.chain_id.clone(),
                            transaction: tx.clone(),
                        });
                        let message_id = message_id_for_tx(&tx);
                        (wire, topic_name, "tx", message_id)
                    }
                    OutboundMessage::Block(block) => {
                        let topic_name = format!("{}-blocks", cfg.chain_id);
                        let wire = serde_json::to_vec(&NetworkMessage::NewBlock {
                            chain_id: cfg.chain_id.clone(),
                            block: block.clone(),
                        });
                        let message_id = message_id_for_block(&block);
                        (wire, topic_name, "block", message_id)
                    }
                    OutboundMessage::CompactRelayReconstructedBlock { .. } => {
                        unreachable!("compact reconstructed blocks are consumed before publish")
                    }
                    OutboundMessage::CompactRelayBlockBatch { .. } => {
                        unreachable!("automatic compact block batches are consumed before publish")
                    }
                    OutboundMessage::DirectGetBlockAcceptedSnapshot { .. } => {
                        // A dedicated authenticated response is never a gossip message.
                        // Real Swarm consumes it before this serialization boundary.
                        continue;
                    }
                    OutboundMessage::InvBlock(hashes) => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let message_id = format!("sync:inv-block:{}", hashes.join(","));
                        let wire = serde_json::to_vec(&NetworkMessage::InvBlock { chain_id: cfg.chain_id.clone(), hashes });
                        (wire, topic_name, "inv-block", message_id)
                    }
                    OutboundMessage::GetHeaders { locator, stop_hash, limit } => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let stop_part = stop_hash.as_deref().unwrap_or("none");
                        let message_id = format!("sync:get-headers:{}:{stop_part}:{limit}", locator.join(","));
                        let wire = serde_json::to_vec(&NetworkMessage::GetHeaders {
                            chain_id: cfg.chain_id.clone(),
                            locator,
                            stop_hash,
                            limit,
                            request_id: None,
                            requested_peer_id: None,
                        });
                        (wire, topic_name, "get-headers", message_id)
                    }
                    OutboundMessage::GetHeadersFrom { peer_id, request_id, locator, stop_hash, limit } => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let message_id = format!("sync:get-headers:{request_id}");
                        let wire = serde_json::to_vec(&NetworkMessage::GetHeaders {
                            chain_id: cfg.chain_id.clone(),
                            locator,
                            stop_hash,
                            limit,
                            request_id: Some(request_id),
                            requested_peer_id: Some(peer_id),
                        });
                        (wire, topic_name, "get-headers-from", message_id)
                    }
                    OutboundMessage::Headers(headers) => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let hashes = headers.iter().map(|h| h.hash.as_str()).collect::<Vec<_>>().join(",");
                        let message_id = format!("sync:headers:{hashes}");
                        let wire = serde_json::to_vec(&NetworkMessage::Headers {
                            chain_id: cfg.chain_id.clone(),
                            headers,
                            request_id: None,
                            requested_peer_id: None,
                        });
                        (wire, topic_name, "headers", message_id)
                    }
                    OutboundMessage::HeadersTo { peer_id, request_id, headers } => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let message_id = format!("sync:headers:{request_id}");
                        let wire = serde_json::to_vec(&NetworkMessage::Headers {
                            chain_id: cfg.chain_id.clone(),
                            headers,
                            request_id: Some(request_id),
                            requested_peer_id: Some(peer_id),
                        });
                        (wire, topic_name, "headers-to", message_id)
                    }
                    OutboundMessage::GetTips => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let inventory = inner.lock().ok().and_then(|mut guard| current_tip_inventory_for_send(&mut guard, &cfg.chain_id, "GetTips"));
                        let wire = encode_network_message_for_transport(&inner, &NetworkMessage::GetTips { chain_id: cfg.chain_id.clone(), inventory });
                        (wire, topic_name, "get-tips", "sync:get-tips".to_string())
                    }
                    OutboundMessage::Tips(tips) => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let message_id = format!("sync:tips:{}", tips.join(","));
                        let inventory = inner.lock().ok().and_then(|mut guard| current_tip_inventory_for_send(&mut guard, &cfg.chain_id, "Tips"));
                        let wire = encode_network_message_for_transport(&inner, &NetworkMessage::Tips { chain_id: cfg.chain_id.clone(), tips, inventory });
                        (wire, topic_name, "tips", message_id)
                    }
                    OutboundMessage::ProtocolSync {
                        peer_id,
                        wire: protocol_sync,
                    } => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let payload_id = serde_json::to_string(&protocol_sync)
                            .unwrap_or_else(|_| protocol_sync.kind().to_string());
                        let message_id = format!(
                            "sync:protocol-v2:{peer_id}:{}:{payload_id}",
                            protocol_sync.kind()
                        );
                        let wire = encode_protocol_sync_for_transport(
                            &inner,
                            &cfg.chain_id,
                            &peer_id,
                            &protocol_sync,
                        );
                        (wire, topic_name, "protocol-sync-v1", message_id)
                    }
                    OutboundMessage::FastSync {
                        peer_id,
                        wire: fast_sync,
                    } => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let payload_id = serde_json::to_string(&fast_sync)
                            .unwrap_or_else(|_| fast_sync.kind().to_string());
                        let message_id = format!(
                            "sync:fast-sync-v1:{peer_id}:{}:{payload_id}",
                            fast_sync.kind()
                        );
                        let wire = encode_fast_sync_for_transport(
                            &inner,
                            &cfg.chain_id,
                            &peer_id,
                            &fast_sync,
                        );
                        (wire, topic_name, "fast-sync-v1", message_id)
                    }
                    OutboundMessage::CompactRelay { .. } => {
                        unreachable!("compact relay sends are consumed before generic publish")
                    }
                    OutboundMessage::GetBlockHeaders(hashes) => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let message_id = format!("sync:get-block-headers:{}", hashes.join(","));
                        let wire = serde_json::to_vec(&NetworkMessage::GetBlockHeaders { chain_id: cfg.chain_id.clone(), hashes });
                        (wire, topic_name, "get-block-headers", message_id)
                    }
                    OutboundMessage::BlockHeaders(headers) => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let message_id = format!("sync:block-headers:{}", headers.iter().map(|h| h.hash.as_str()).collect::<Vec<_>>().join(","));
                        let wire = serde_json::to_vec(&NetworkMessage::BlockHeaders { chain_id: cfg.chain_id.clone(), headers });
                        (wire, topic_name, "block-headers", message_id)
                    }
                    OutboundMessage::GetBlock(hash) => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let message_id = format!("sync:get-block:{hash}");
                        let wire = serde_json::to_vec(&NetworkMessage::GetBlock { chain_id: cfg.chain_id.clone(), hash, request_id: None, requesting_peer_id: None, requested_peer_id: None, request_kind: Some("generic".into()) });
                        (wire, topic_name, "get-block", message_id)
                    }
                    OutboundMessage::GetBlockFrom { peer_id, hash, request_id } => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let message_id = format!("sync:get-block:{request_id}");
                        let wire = serde_json::to_vec(&NetworkMessage::GetBlock { chain_id: cfg.chain_id.clone(), hash, request_id: Some(request_id), requesting_peer_id: None, requested_peer_id: Some(peer_id), request_kind: Some("generic".into()) });
                        (wire, topic_name, "get-block-from", message_id)
                    }
                    OutboundMessage::BlockData { block, request_id, request_hash } => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let message_id = block.as_ref().map(message_id_for_block).unwrap_or_else(|| {
                            request_hash
                                .as_ref()
                                .map(|hash| format!("sync:block-data-missing:{hash}"))
                                .unwrap_or_else(|| "sync:block-data:none".to_string())
                        });
                        let wire = serde_json::to_vec(&NetworkMessage::BlockData { chain_id: cfg.chain_id.clone(), block, request_id, request_hash });
                        (wire, topic_name, "block-data", message_id)
                    }
                };

                    note_swarm_event(&inner, format!("publish-attempt:{topic_name}"));
                    record_publish(&inner, &topic_name, message_kind, &message_id);

                    if let Ok(bytes) = wire {
                        // v0.6.9 keeps one canonical wire path while the actual Swarm
                        // publish/poll code is staged. The bytes are decoded through the
                        // same dispatcher that the live Swarm loop will use.
                        dispatch_network_message(&cfg.chain_id, &bytes, None, &inner, &inbound_tx);
                    }

                    let _ = &topics; // reserved for real gossipsub publish bindings
                }
            }
            _ = sleep(Duration::from_secs(5)) => {
                let heartbeat = encode_network_message_for_transport(&inner, &NetworkMessage::GetTips {
                    chain_id: cfg.chain_id.clone(),
                    inventory: inner.lock().ok().and_then(|mut guard| current_tip_inventory_for_send(&mut guard, &cfg.chain_id, "GetTips")),
                });
                note_swarm_event(&inner, "heartbeat:get-tips");
                if let Ok(bytes) = heartbeat {
                    dispatch_network_message(&cfg.chain_id, &bytes, None, &inner, &inbound_tx);
                }
            }
            _ = sleep(Duration::from_secs(13)) => {
                let event = "NewListenAddr(/memory/placeholder)".to_string();
                note_swarm_event(&inner, format!("swarm-skeleton:{event}"));
            }
            else => break,
        }
    }
}

#[derive(NetworkBehaviour)]
struct PulseBehaviour {
    gossipsub: gossipsub::Behaviour,
    ping: ping::Behaviour,
    // First transport-stage only: outbound negotiation, with NO live send_request
    // call sites and NO advertised inbound GetBlock service until the daemon
    // storage responder and authenticated inflight correlation are integrated.
    direct_getblock: DirectGetBlockSwarmBehaviourV1,
}

fn handle_connection_established(
    inner: &Arc<Mutex<InnerState>>,
    pending_bootnode_dials: &mut HashSet<PeerId>,
    peer_id: &PeerId,
    direction: &str,
) {
    if let Ok(mut guard) = inner.lock() {
        let is_bootnode = is_configured_bootnode_peer(&guard, peer_id);
        let peer_key = peer_id.to_string();
        if is_bootnode {
            pending_bootnode_dials.remove(peer_id);
            guard.pending_bootnode_dials.remove(&peer_key);
            guard.pending_bootnode_dial_started_at.remove(&peer_key);
            guard.bootnode_next_redial_at.remove(&peer_key);
            guard
                .bootnode_redial_backoff_secs
                .insert(peer_key.clone(), 1);
        }
        let count = guard
            .active_connections
            .entry(peer_key.clone())
            .or_insert(0);
        *count = count.saturating_add(1);
        let active_count = *count;
        guard.connection_established_total = guard.connection_established_total.saturating_add(1);
        record_peer_lifecycle_event(&mut guard, "connection_established");
        record_peer_lifecycle_event(&mut guard, &format!("{direction}_connected"));
        if direction == "inbound" {
            guard.bootnode_inbound_connections_seen_total = guard
                .bootnode_inbound_connections_seen_total
                .saturating_add(1);
        }
        guard.last_connection_established_peer = Some(peer_key.clone());
        guard.last_peer_state_transition = Some(format!("{peer_key}:connected"));
        guard.peer_connection_final_state.insert(
            peer_key.clone(),
            PeerConnectionFinalState {
                peer_id: peer_key.clone(),
                direction: direction.to_string(),
                state: "connected".to_string(),
                active_connections: active_count,
                last_event_unix: Some(now_unix()),
                last_error: None,
                last_disconnect_reason: None,
            },
        );
        guard.last_bootnode_dial_error = None;
        if is_bootnode {
            guard.bootnode_reconnect_success_total =
                guard.bootnode_reconnect_success_total.saturating_add(1);
        }
        // A libp2p connection-established event can be transient; defer zero-peer
        // recovery success accounting until the next fresh status/cooldown pass
        // observes the peer as still connected.
        if is_bootnode
            && !guard
                .bootstrap_connected_peer_ids
                .iter()
                .any(|id| id == &peer_key)
        {
            guard.bootstrap_connected_peer_ids.push(peer_key);
        }
    }
    register_peer_result(inner, &peer_id.to_string(), true);
}

fn handle_connection_closed(
    inner: &Arc<Mutex<InnerState>>,
    pending_bootnode_dials: &mut HashSet<PeerId>,
    bootnode_next_redial_at: &mut HashMap<PeerId, u64>,
    bootnode_redial_backoff_secs: &mut HashMap<PeerId, u64>,
    peer_id: &PeerId,
    reason: String,
    direction: &str,
) -> bool {
    let mut should_mark_disconnected = false;
    if let Ok(mut guard) = inner.lock() {
        let peer_key = peer_id.to_string();
        let is_bootnode = is_configured_bootnode_peer(&guard, peer_id);
        let remaining_count = {
            if let Some(entry) = guard.active_connections.get_mut(&peer_key) {
                *entry = entry.saturating_sub(1);
                *entry
            } else {
                0
            }
        };
        guard.last_connection_closed_peer = Some(peer_key.clone());
        guard.connection_closed_total = guard.connection_closed_total.saturating_add(1);
        record_peer_lifecycle_event(&mut guard, "connection_closed");
        record_peer_lifecycle_event(&mut guard, &format!("{direction}_disconnected"));
        *guard
            .disconnect_reason_counts
            .entry(reason.clone())
            .or_insert(0) += 1;
        guard.last_connection_closed_reason = Some(reason.clone());
        guard.last_connection_closed_remaining_count = Some(remaining_count);
        guard.last_disconnect_reason = Some(reason.clone());
        guard.peer_connection_final_state.insert(
            peer_key.clone(),
            PeerConnectionFinalState {
                peer_id: peer_key.clone(),
                direction: direction.to_string(),
                state: if remaining_count == 0 {
                    "disconnected"
                } else {
                    "connected"
                }
                .to_string(),
                active_connections: remaining_count,
                last_event_unix: Some(now_unix()),
                last_error: None,
                last_disconnect_reason: Some(reason),
            },
        );
        if remaining_count == 0 {
            guard.last_peer_state_transition = Some(format!("{peer_key}:disconnected"));
            guard
                .protocol_capability_transport
                .peer_disconnected(&peer_key);
            guard.compact_relay_runtime.peer_disconnected(&peer_key);
            guard.active_connections.remove(&peer_key);
            if let Some(entry) = guard.remote_selected_tip_inventory.get_mut(&peer_key) {
                entry.status.connected = false;
                entry.status.direct_request_capable = false;
            }
            should_mark_disconnected = true;

            if is_bootnode {
                pending_bootnode_dials.remove(peer_id);
                guard.pending_bootnode_dials.remove(&peer_key);
                guard.pending_bootnode_dial_started_at.remove(&peer_key);
                let now = now_unix();
                let current = guard
                    .bootnode_redial_backoff_secs
                    .get(&peer_key)
                    .copied()
                    .unwrap_or(1)
                    .max(1);
                let next = (current.saturating_mul(2)).min(10);
                let isolated_after_close = mode_connected_peers_are_real_network(&guard.mode)
                    && guard.connected_peers.is_empty()
                    && guard.active_connections.is_empty()
                    && !guard.bootnodes_configured.is_empty();
                let next_at = if isolated_after_close {
                    guard.peer_zero_since_unix.get_or_insert(now);
                    now
                } else {
                    now.saturating_add(current)
                };
                bootnode_redial_backoff_secs.insert(*peer_id, next);
                bootnode_next_redial_at.insert(*peer_id, next_at);
                guard
                    .bootnode_redial_backoff_secs
                    .insert(peer_key.clone(), next);
                guard.bootnode_next_redial_at.insert(peer_key, next_at);
            }
        }
    }
    should_mark_disconnected
}

fn handle_outgoing_connection_error(
    inner: &Arc<Mutex<InnerState>>,
    pending_bootnode_dials: &mut HashSet<PeerId>,
    peer_id: &PeerId,
    error: &str,
) -> bool {
    if let Ok(mut guard) = inner.lock() {
        let is_bootnode = is_configured_bootnode_peer(&guard, peer_id);
        if is_bootnode {
            pending_bootnode_dials.remove(peer_id);
            let peer_key = peer_id.to_string();
            guard.pending_bootnode_dials.remove(&peer_key);
            guard.peer_zero_reconnect_pending.remove(&peer_key);
            guard.last_peer_reconnect_blocked_reason = Some("dial_failed".to_string());
            guard.pending_bootnode_dial_started_at.remove(&peer_key);
            let now = now_unix();
            let current = guard
                .bootnode_redial_backoff_secs
                .get(&peer_key)
                .copied()
                .unwrap_or(1)
                .max(1);
            let next = (current.saturating_mul(2)).min(10);
            guard
                .bootnode_next_redial_at
                .insert(peer_key.clone(), now.saturating_add(current));
            guard
                .bootnode_redial_backoff_secs
                .insert(peer_key.clone(), next);
            guard.bootnode_redial_failures = guard.bootnode_redial_failures.saturating_add(1);
            guard.last_bootnode_dial_error = Some(error.to_string());
        }
        let peer_key = peer_id.to_string();
        guard.last_outgoing_connection_error_peer = Some(peer_key.clone());
        guard.last_dial_error = Some(error.to_string());
        record_peer_lifecycle_event(&mut guard, "outgoing_connection_error");
        record_peer_error(
            &mut guard,
            &peer_key,
            "outgoing_connection_error",
            error.to_string(),
            now_unix(),
        );
        let active_connections = guard
            .active_connections
            .get(&peer_key)
            .copied()
            .unwrap_or(0);
        guard.peer_connection_final_state.insert(
            peer_key.clone(),
            PeerConnectionFinalState {
                peer_id: peer_key.clone(),
                direction: "outbound".to_string(),
                state: "error".to_string(),
                active_connections,
                last_event_unix: Some(now_unix()),
                last_error: Some(error.to_string()),
                last_disconnect_reason: None,
            },
        );
    }
    inner
        .lock()
        .ok()
        .and_then(|guard| guard.active_connections.get(&peer_id.to_string()).copied())
        .unwrap_or(0)
        == 0
}

/// A Noise connection alone is not evidence that its remote Gossipsub peer has
/// subscribed to our chain's sync topic. A one-shot GetTips retry is allowed
/// only for the matching authenticated remote subscription in this connection.
fn should_retry_get_tips_on_remote_sync_subscription_v1(
    chain_id: &str,
    remote_topic: &str,
    authenticated_connected: bool,
    already_sent_for_connection: bool,
) -> bool {
    authenticated_connected
        && !already_sent_for_connection
        && remote_topic == format!("{chain_id}-sync")
}

/// Count only actual authenticated remote subscription events for this chain's
/// Gossipsub sync topic. A local subscription (subscriptions_active == 3)
/// does NOT prove there is an eligible remote subscriber or a healthy mesh.
/// Never use these observations to override the separate direct Noise hard gate.
fn record_remote_sync_subscription(
    state: &mut InnerState,
    peer_id: &PeerId,
    topic: &str,
    subscribed: bool,
    authenticated_connected: bool,
) -> bool {
    if !authenticated_connected
        || !mode_connected_peers_are_real_network(&state.mode)
        || topic != format!("{}-sync", state.chain_id)
    {
        return false;
    }
    if subscribed {
        // Observability is bounded and never grants routing privileges.
        if state.remote_sync_subscribed_peers.len() >= 1024 {
            return false;
        }
        if state
            .remote_sync_subscribed_peers
            .insert(peer_id.to_string())
        {
            state.remote_sync_subscription_events_total = state
                .remote_sync_subscription_events_total
                .saturating_add(1);
            return true;
        }
    } else if state
        .remote_sync_subscribed_peers
        .remove(&peer_id.to_string())
    {
        state.remote_sync_unsubscription_events_total = state
            .remote_sync_unsubscription_events_total
            .saturating_add(1);
        return true;
    }
    false
}

fn forget_remote_sync_subscription_on_final_disconnect(
    state: &mut InnerState,
    peer_id: &PeerId,
) -> bool {
    state
        .remote_sync_subscribed_peers
        .remove(&peer_id.to_string())
}

fn remote_sync_subscribed_peers_snapshot(state: &InnerState) -> Vec<String> {
    let mut peers = state
        .remote_sync_subscribed_peers
        .iter()
        .cloned()
        .collect::<Vec<_>>();
    peers.sort_unstable();
    peers
}

// Unlike the one-shot delivery tracker, this authorization follows the
// authenticated subscription event, NOT successful publication. Otherwise
// transient Gossipsub congestion permanently disables periodic repair.
fn authenticated_periodic_tip_refresh_allowed<F: Fn(&String) -> bool>(
    observed_subscriptions: &HashSet<String>,
    connected: F,
) -> bool {
    observed_subscriptions.iter().any(connected)
}

// A Noise connection is not necessarily a working Gossipsub route. Repair
// only the isolated, configured bootstrap case after sustained explicit
// publish failures, never disconnect a healthy sync route or all peers.
fn sole_bootstrap_sync_repair_due(
    no_subscriber_secs: u64,
    since_last_repair_secs: Option<u64>,
    connected_count: usize,
    sole_peer_is_bootstrap: bool,
    has_sync_subscriber: bool,
) -> bool {
    no_subscriber_secs >= 30
        && since_last_repair_secs.is_none_or(|elapsed| elapsed >= 120)
        && connected_count == 1
        && sole_peer_is_bootstrap
        && !has_sync_subscriber
}

// The timer belongs to a sole configured bootstrap, never an outage with
// zero connections. Connection lifecycle events also clear this observation.
fn observe_sole_bootstrap_sync_failure(
    observation: &mut Option<(PeerId, std::time::Instant)>,
    sole_bootstrap: Option<PeerId>,
    now: std::time::Instant,
) {
    match sole_bootstrap {
        Some(peer) if observation.as_ref().is_some_and(|(old, _)| *old == peer) => {}
        Some(peer) => *observation = Some((peer, now)),
        None => *observation = None,
    }
}

/// Gossipsub configuration for the real runtime.
///
/// Every node publishes with `MessageAuthenticity::Signed`, so `Strict`
/// validation (author, sequence number and signature required and checked)
/// accepts all honest traffic. The previous `Permissive` mode also accepted
/// messages with no author or signature, validating only the fields present:
/// such a message could carry any sequence number, so it got a fresh default
/// message id and was forwarded through the mesh. Downstream, with no author,
/// P2P accounting falls back to the forwarding neighbour, so rate limits and
/// penalties for an injected message landed on honest forwarders instead of
/// its origin.
/// Largest gossipsub message the node sends or accepts. It must hold the
/// wire form of any consensus-valid block (`MAX_BLOCK_WIRE_JSON_BYTES`, #1683)
/// inside a `NewBlock` or `BlockData` envelope, plus gossipsub framing (source,
/// sequence number, signature, key, topic). The libp2p default of 64 KiB
/// could not carry blocks above roughly 105 typical transactions.
pub const MAX_GOSSIP_MESSAGE_BYTES: usize =
    pulsedag_core::block_size::MAX_BLOCK_WIRE_JSON_BYTES + 64 * 1024;
const _: () =
    assert!(MAX_GOSSIP_MESSAGE_BYTES > pulsedag_core::block_size::MAX_BLOCK_WIRE_JSON_BYTES);

/// The production gossipsub configuration (also used by integration tests).
pub fn pulsedag_gossipsub_config() -> gossipsub::Config {
    let mut builder = gossipsub::ConfigBuilder::default();
    builder.validation_mode(ValidationMode::Strict);
    // Hold every message until this node has dispatched it, so a message it
    // sheds or drops is not forwarded to its other peers (#1757).
    builder.validate_messages();
    builder.max_transmit_size(MAX_GOSSIP_MESSAGE_BYTES);
    builder
        .build()
        .expect("PulseDAG gossipsub configuration is valid")
}

async fn run_libp2p_real_runtime(
    cfg: Libp2pConfig,
    local_key: identity::Keypair,
    topics: Vec<gossipsub::IdentTopic>,
    inner: Arc<Mutex<InnerState>>,
    mut outbound_rx: mpsc::UnboundedReceiver<OutboundMessage>,
    inbound_tx: InboundSender,
) {
    let gossip = match gossipsub::Behaviour::new(
        MessageAuthenticity::Signed(local_key.clone()),
        pulsedag_gossipsub_config(),
    ) {
        Ok(v) => v,
        Err(e) => {
            note_swarm_event(&inner, format!("swarm-init-failed:gossipsub:{e}"));
            return;
        }
    };

    let ping = ping::Behaviour::new(ping::Config::new());
    // Only attaches an outbound-capable protocol to the authenticated Noise
    // Swarm. This slice deliberately issues no direct request and cannot serve
    // an inbound request. Do not route GetBlockFrom until exact daemon response
    // channel handling and request correlation land in a separate reviewed PR.
    let direct_getblock = direct_getblock_outbound_only_behaviour_v1();

    let mut swarm = match SwarmBuilder::with_existing_identity(local_key)
        .with_tokio()
        .with_tcp(
            libp2p::tcp::Config::default(),
            libp2p::noise::Config::new,
            libp2p::yamux::Config::default,
        ) {
        Ok(builder) => match builder.with_behaviour(|_| PulseBehaviour {
            gossipsub: gossip,
            ping,
            direct_getblock,
        }) {
            Ok(builder) => builder
                .with_swarm_config(|cfg| {
                    cfg.with_idle_connection_timeout(StdDuration::from_secs(300))
                })
                .build(),
            Err(e) => {
                note_swarm_event(&inner, format!("swarm-init-failed:behaviour:{e}"));
                return;
            }
        },
        Err(e) => {
            note_swarm_event(&inner, format!("swarm-init-failed:transport:{e}"));
            return;
        }
    };

    // The pending book belongs to THIS Swarm's request-response ID namespace.
    // Creating it does not issue requests, advertise inbound service or admit blocks.
    let mut direct_getblock_bindings =
        match DirectGetBlockSwarmBindingsV1::new(&cfg.chain_id, *swarm.local_peer_id()) {
            Ok(bindings) => bindings,
            Err(error) => {
                note_swarm_event(
                    &inner,
                    format!("swarm-init-failed:direct-getblock-book:{error:?}"),
                );
                return;
            }
        };
    // Move-only response channels belong to THIS actual authenticated Swarm.
    // Keep inbound protocol disabled until the whole request/response path and
    // independently verified 5N>=32 rejoin evidence exist.
    let mut direct_getblock_response_channels =
        match DirectGetBlockLibp2pResponseChannelsV1::new(&cfg.chain_id, *swarm.local_peer_id()) {
            Ok(channels) => channels,
            Err(error) => {
                note_swarm_event(
                    &inner,
                    format!("swarm-init-failed:direct-getblock-channels:{error:?}"),
                );
                return;
            }
        };

    let listen_addr = match cfg.listen_addr.parse::<Multiaddr>() {
        Ok(addr) => addr,
        Err(e) => {
            note_swarm_event(
                &inner,
                format!(
                    "swarm-init-failed:invalid-listen-addr:{}:{e}",
                    cfg.listen_addr
                ),
            );
            return;
        }
    };
    if let Err(e) = swarm.listen_on(listen_addr.clone()) {
        note_swarm_event(&inner, format!("swarm-init-failed:listen:{e}"));
        return;
    }

    for topic in &topics {
        let _ = swarm.behaviour_mut().gossipsub.subscribe(topic);
    }

    note_swarm_event(&inner, "swarm-real-started");
    note_swarm_event(&inner, format!("listen-attempt:{listen_addr}"));
    let mut pending_bootnode_dials: HashSet<PeerId> = HashSet::new();
    // Only an actual Gossipsub remote topic subscription may close this
    // bootstrap race; do not treat TCP/Noise connection as topic membership.
    // Mark only after a successful publish, and clear on final disconnect.
    let mut tips_refreshed_after_remote_sync_subscription: HashSet<PeerId> = HashSet::new();
    let mut sync_no_subscriber_since: Option<(PeerId, std::time::Instant)> = None;
    let mut last_sync_subscription_repair: Option<std::time::Instant> = None;
    let bootstrap_peers = parse_bootstrap(&cfg.bootstrap);
    for (peer_id, addr) in &bootstrap_peers {
        if let Ok(mut guard) = inner.lock() {
            guard.peer_book.entry(peer_id.to_string()).or_default();
            guard.bootstrap_dial_attempts = guard.bootstrap_dial_attempts.saturating_add(1);
        }
        note_swarm_event(&inner, format!("dial-attempt:bootstrap:{peer_id}:{addr}"));
        if let Err(e) = swarm.dial(addr.clone()) {
            if let Ok(mut guard) = inner.lock() {
                guard.bootstrap_dial_failures = guard.bootstrap_dial_failures.saturating_add(1);
                guard.last_bootnode_dial_error = Some(e.to_string());
            }
            note_swarm_event(
                &inner,
                format!("bootstrap-dial-failed:{peer_id}:{addr}:{e}"),
            );
        } else {
            pending_bootnode_dials.insert(*peer_id);
            if let Ok(mut guard) = inner.lock() {
                guard.pending_bootnode_dials.insert(peer_id.to_string());
                guard
                    .pending_bootnode_dial_started_at
                    .insert(peer_id.to_string(), now_unix());
                guard
                    .bootnode_redial_backoff_secs
                    .insert(peer_id.to_string(), 1);
                guard.bootnode_next_redial_at.remove(&peer_id.to_string());
                guard.bootstrap_dial_successes = guard.bootstrap_dial_successes.saturating_add(1);
            }
            note_swarm_event(&inner, format!("bootstrap-dialing:{peer_id}:{addr}"));
        }
    }
    let mut outbound_queue = OutboundPriorityQueue::default();
    let mut bootnode_next_redial_at: HashMap<PeerId, u64> = HashMap::new();
    let mut bootnode_redial_backoff_secs: HashMap<PeerId, u64> = HashMap::new();
    let mut bootnode_redial_tick = tokio::time::interval(Duration::from_secs(3));
    bootnode_redial_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Bounded refresh from observed authenticated subscribers, independent of prior publish success.
    let mut authenticated_tip_refresh_tick = tokio::time::interval(Duration::from_secs(15));
    authenticated_tip_refresh_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            Some(msg) = outbound_rx.recv() => {
                enqueue_outbound_message(&inner, &mut outbound_queue, msg);
                drain_outbound_rx_to_priority_queue(&inner, &mut outbound_rx, &mut outbound_queue);
                while let Some(msg) = pop_outbound_message(&inner, &mut outbound_queue) {
                    // Second fail-closed boundary: prohibit even direct queue
                    // injection from reaching a Gossipsub serialization arm.
                    if matches!(
                        &msg,
                        OutboundMessage::GetBlock(_) | OutboundMessage::BlockData { .. }
                    ) && enforce_getblock_legacy_broadcast_policy(
                            DIRECT_GETBLOCK_LIVE_REQUESTS_ENABLED,
                        )
                        .is_err()
                    {
                        note_swarm_event(&inner, "direct-getblock-legacy-broadcast-rejected");
                        continue;
                    }
                    let msg = match msg {
                        OutboundMessage::GetBlockFrom { peer_id, hash, request_id }
                            if DIRECT_GETBLOCK_LIVE_REQUESTS_ENABLED =>
                        {
                            // Direct mode has NO Gossipsub fallback, including
                            // when peer authorization, queue or quotas reject.
                            // This is the exact daemon-local request minted by
                            // request_block_from, not an ID copied from the wire.
                            let original = inner.lock().ok().and_then(|guard| {
                                guard
                                    .outstanding_getblock_requests
                                    .get(&request_id)
                                    .filter(|pending| {
                                        !pending.completed
                                            && pending.target_peer_id == peer_id
                                            && pending.block_hash == hash
                                    })
                                    .map(|_| PeerAddressedBlockRequest {
                                        request_id: request_id.clone(),
                                        requested_peer_id: peer_id.clone(),
                                        block_hash: hash.clone(),
                                        sent_at: now_unix(),
                                    })
                            });
                            let Some(original) = original else {
                                note_swarm_event(
                                    &inner,
                                    "direct-getblock-rejected:no-matching-local-ticket",
                                );
                                continue;
                            };
                            let connected = original
                                .requested_peer_id
                                .parse::<PeerId>()
                                .map(|target| swarm.is_connected(&target))
                                .unwrap_or(false);
                            let issued = direct_getblock_bindings.issue_daemon_request_with(
                                &original,
                                connected,
                                std::time::Instant::now(),
                                |target, wire| {
                                    let live_direct_behaviour =
                                        &mut swarm.behaviour_mut().direct_getblock;
                                    live_direct_behaviour.send_request(target, wire)
                                },
                            );
                            match issued {
                                Ok(_transport_id) => {
                                    note_swarm_event(
                                        &inner,
                                        "direct-getblock-issued:authenticated-noise",
                                    );
                                }
                                Err(error) => {
                                    if let Ok(mut guard) = inner.lock() {
                                        guard.outstanding_getblock_requests.remove(&request_id);
                                        guard.peer_addressed_getblock_transport_error_total =
                                            guard.peer_addressed_getblock_transport_error_total
                                                .saturating_add(1);
                                    }
                                    note_swarm_event(
                                        &inner,
                                        format!("direct-getblock-issue-rejected:{error:?}"),
                                    );
                                }
                            }
                            // A direct rejection is a transport failure, NEVER
                            // an authenticated Missing block response. The
                            // daemon must retry within its own bounded policy.
                            continue;
                        }
                        OutboundMessage::DirectGetBlockAcceptedSnapshot { ticket, snapshot } => {
                            // Consume only the exact real Noise response channel.
                            // Rejected/expired channels NEVER fall back to Gossipsub.
                            if let Err(error) = direct_getblock_response_channels
                                .respond_from_accepted_snapshot(
                                    ticket.local_token,
                                    &ticket.authenticated_remote,
                                    &snapshot,
                                    std::time::Instant::now(),
                                    |channel, bytes| {
                                        swarm.behaviour_mut().direct_getblock
                                            .send_response(channel, bytes)
                                            .is_ok()
                                    },
                                )
                            {
                                note_swarm_event(
                                    &inner,
                                    format!("direct-getblock-response-rejected:{error:?}"),
                                );
                            }
                            continue;
                        }
                        OutboundMessage::CompactRelayReconstructedBlock { peer_id, block } => {
                            if let Err(error) = dispatch_reconstructed_compact_block_v1(
                                &cfg.chain_id,
                                &peer_id,
                                block,
                                &inner,
                                &inbound_tx,
                            ) {
                                note_swarm_event(
                                    &inner,
                                    format!("compact-relay-reinject-failed:{peer_id}:{error}"),
                                );
                            }
                            continue;
                        }
                        OutboundMessage::CompactRelay {
                            peer_id,
                            wire: compact_relay,
                        } => {
                            let topic_name = format!("{}-sync", cfg.chain_id);
                            let payload_id = serde_json::to_string(&compact_relay)
                                .unwrap_or_else(|_| compact_relay.kind().to_string());
                            let message_id = format!(
                                "sync:compact-relay-v1:{peer_id}:{}:{payload_id}",
                                compact_relay.kind()
                            );
                            note_swarm_event(&inner, format!("publish-attempt:{topic_name}"));
                            record_publish(
                                &inner,
                                &topic_name,
                                "compact-relay-v1",
                                &message_id,
                            );
                            match encode_compact_relay_for_transport(
                                &inner,
                                &cfg.chain_id,
                                &peer_id,
                                &compact_relay,
                            ) {
                                Ok(bytes) => {
                                    let topic = gossipsub::IdentTopic::new(topic_name);
                                    if let Err(error) =
                                        swarm.behaviour_mut().gossipsub.publish(topic, bytes)
                                    {
                                        note_swarm_event(
                                            &inner,
                                            format!(
                                                "compact-relay-send-failed:{peer_id}:publish:{error}"
                                            ),
                                        );
                                        let _ = inbound_tx.send(
                                            InboundEvent::CompactRelaySendFailed {
                                                peer_id,
                                                wire: compact_relay,
                                                error: format!("publish:{error}"),
                                            },
                                        );
                                    }
                                }
                                Err(error) => {
                                    note_swarm_event(
                                        &inner,
                                        format!(
                                            "compact-relay-send-failed:{peer_id}:encode:{error}"
                                        ),
                                    );
                                    let _ = inbound_tx.send(
                                        InboundEvent::CompactRelaySendFailed {
                                            peer_id,
                                            wire: compact_relay,
                                            error: format!("encode:{error}"),
                                        },
                                    );
                                }
                            }
                            continue;
                        }
                        OutboundMessage::CompactRelayBlockBatch {
                            peer_ids,
                            wire,
                            fallback_block,
                        } => {
                            match prepare_automatic_compact_block_relay_v1(
                                &inner,
                                &cfg.chain_id,
                                &peer_ids,
                                &wire,
                                &fallback_block,
                            ) {
                                Ok(PreparedAutomaticBlockRelayV1::Compact(prepared)) => {
                                    let mut compact_publish_failed = false;
                                    for item in prepared {
                                        record_prepared_block_publish_v1(&inner, &item);
                                        let topic =
                                            gossipsub::IdentTopic::new(item.topic_name.clone());
                                        if let Err(error) =
                                            swarm.behaviour_mut().gossipsub.publish(topic, item.bytes)
                                        {
                                            note_swarm_event(
                                                &inner,
                                                format!(
                                                    "compact-relay-auto-publish-failed:{error}"
                                                ),
                                            );
                                            compact_publish_failed = true;
                                            break;
                                        }
                                    }

                                    if compact_publish_failed {
                                        match prepare_full_block_publish_v1(
                                            &cfg.chain_id,
                                            &fallback_block,
                                        ) {
                                            Ok(item) => {
                                                record_prepared_block_publish_v1(&inner, &item);
                                                let topic = gossipsub::IdentTopic::new(
                                                    item.topic_name.clone(),
                                                );
                                                if let Err(error) = swarm
                                                    .behaviour_mut()
                                                    .gossipsub
                                                    .publish(topic, item.bytes)
                                                {
                                                    note_swarm_event(
                                                        &inner,
                                                        format!(
                                                            "compact-relay-auto-full-fallback-failed:{error}"
                                                        ),
                                                    );
                                                }
                                            }
                                            Err(error) => {
                                                note_swarm_event(
                                                    &inner,
                                                    format!(
                                                        "compact-relay-auto-full-fallback-encode-failed:{error}"
                                                    ),
                                                );
                                            }
                                        }
                                    }
                                }
                                Ok(PreparedAutomaticBlockRelayV1::Full(item)) => {
                                    record_prepared_block_publish_v1(&inner, &item);
                                    let topic =
                                        gossipsub::IdentTopic::new(item.topic_name.clone());
                                    if let Err(error) =
                                        swarm.behaviour_mut().gossipsub.publish(topic, item.bytes)
                                    {
                                        note_swarm_event(
                                            &inner,
                                            format!(
                                                "compact-relay-auto-full-publish-failed:{error}"
                                            ),
                                        );
                                    }
                                }
                                Err(error) => {
                                    note_swarm_event(
                                        &inner,
                                        format!("compact-relay-auto-prepare-failed:{error}"),
                                    );
                                }
                            }
                            continue;
                        }
                        other => other,
                    };
                    // Only the legacy GetBlock Gossipsub path uses this
                    // failure correlation. Direct Noise sends are separately
                    // hard OFF and must not fall back to a broadcast.
                    let legacy_getblock_publish = match &msg {
                        OutboundMessage::GetBlockFrom { peer_id, hash, request_id } => {
                            Some((peer_id.clone(), hash.clone(), request_id.clone()))
                        }
                        _ => None,
                    };
                    let (wire, topic_name, message_kind, message_id) = match msg {
                    OutboundMessage::Transaction(tx) => {
                        let topic_name = format!("{}-txs", cfg.chain_id);
                        let wire = serde_json::to_vec(&NetworkMessage::NewTransaction {
                            chain_id: cfg.chain_id.clone(),
                            transaction: tx.clone(),
                        });
                        let message_id = message_id_for_tx(&tx);
                        (wire, topic_name, "tx", message_id)
                    }
                    OutboundMessage::Block(block) => {
                        let topic_name = format!("{}-blocks", cfg.chain_id);
                        let wire = serde_json::to_vec(&NetworkMessage::NewBlock {
                            chain_id: cfg.chain_id.clone(),
                            block: block.clone(),
                        });
                        let message_id = message_id_for_block(&block);
                        (wire, topic_name, "block", message_id)
                    }
                    OutboundMessage::CompactRelayReconstructedBlock { .. } => {
                        unreachable!("compact reconstructed blocks are consumed before publish")
                    }
                    OutboundMessage::CompactRelayBlockBatch { .. } => {
                        unreachable!("automatic compact block batches are consumed before publish")
                    }
                    OutboundMessage::DirectGetBlockAcceptedSnapshot { .. } => {
                        // A dedicated authenticated response is never a gossip message.
                        // Real Swarm consumes it before this serialization boundary.
                        continue;
                    }
                    OutboundMessage::InvBlock(hashes) => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let message_id = format!("sync:inv-block:{}", hashes.join(","));
                        let wire = serde_json::to_vec(&NetworkMessage::InvBlock { chain_id: cfg.chain_id.clone(), hashes });
                        (wire, topic_name, "inv-block", message_id)
                    }
                    OutboundMessage::GetHeaders { locator, stop_hash, limit } => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let stop_part = stop_hash.as_deref().unwrap_or("none");
                        let message_id = format!("sync:get-headers:{}:{stop_part}:{limit}", locator.join(","));
                        let wire = serde_json::to_vec(&NetworkMessage::GetHeaders {
                            chain_id: cfg.chain_id.clone(),
                            locator,
                            stop_hash,
                            limit,
                            request_id: None,
                            requested_peer_id: None,
                        });
                        (wire, topic_name, "get-headers", message_id)
                    }
                    OutboundMessage::GetHeadersFrom { peer_id, request_id, locator, stop_hash, limit } => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let message_id = format!("sync:get-headers:{request_id}");
                        let wire = serde_json::to_vec(&NetworkMessage::GetHeaders {
                            chain_id: cfg.chain_id.clone(),
                            locator,
                            stop_hash,
                            limit,
                            request_id: Some(request_id),
                            requested_peer_id: Some(peer_id),
                        });
                        (wire, topic_name, "get-headers-from", message_id)
                    }
                    OutboundMessage::Headers(headers) => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let hashes = headers.iter().map(|h| h.hash.as_str()).collect::<Vec<_>>().join(",");
                        let message_id = format!("sync:headers:{hashes}");
                        let wire = serde_json::to_vec(&NetworkMessage::Headers {
                            chain_id: cfg.chain_id.clone(),
                            headers,
                            request_id: None,
                            requested_peer_id: None,
                        });
                        (wire, topic_name, "headers", message_id)
                    }
                    OutboundMessage::HeadersTo { peer_id, request_id, headers } => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let message_id = format!("sync:headers:{request_id}");
                        let wire = serde_json::to_vec(&NetworkMessage::Headers {
                            chain_id: cfg.chain_id.clone(),
                            headers,
                            request_id: Some(request_id),
                            requested_peer_id: Some(peer_id),
                        });
                        (wire, topic_name, "headers-to", message_id)
                    }
                    OutboundMessage::GetTips => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let inventory = inner.lock().ok().and_then(|mut guard| current_tip_inventory_for_send(&mut guard, &cfg.chain_id, "GetTips"));
                        let wire = encode_network_message_for_transport(&inner, &NetworkMessage::GetTips { chain_id: cfg.chain_id.clone(), inventory });
                        (wire, topic_name, "get-tips", "sync:get-tips".to_string())
                    }
                    OutboundMessage::Tips(tips) => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let message_id = format!("sync:tips:{}", tips.join(","));
                        let inventory = inner.lock().ok().and_then(|mut guard| current_tip_inventory_for_send(&mut guard, &cfg.chain_id, "Tips"));
                        let wire = encode_network_message_for_transport(&inner, &NetworkMessage::Tips { chain_id: cfg.chain_id.clone(), tips, inventory });
                        (wire, topic_name, "tips", message_id)
                    }
                    OutboundMessage::ProtocolSync {
                        peer_id,
                        wire: protocol_sync,
                    } => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let payload_id = serde_json::to_string(&protocol_sync)
                            .unwrap_or_else(|_| protocol_sync.kind().to_string());
                        let message_id = format!(
                            "sync:protocol-v2:{peer_id}:{}:{payload_id}",
                            protocol_sync.kind()
                        );
                        let wire = encode_protocol_sync_for_transport(
                            &inner,
                            &cfg.chain_id,
                            &peer_id,
                            &protocol_sync,
                        );
                        (wire, topic_name, "protocol-sync-v1", message_id)
                    }
                    OutboundMessage::FastSync {
                        peer_id,
                        wire: fast_sync,
                    } => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let payload_id = serde_json::to_string(&fast_sync)
                            .unwrap_or_else(|_| fast_sync.kind().to_string());
                        let message_id = format!(
                            "sync:fast-sync-v1:{peer_id}:{}:{payload_id}",
                            fast_sync.kind()
                        );
                        let wire = encode_fast_sync_for_transport(
                            &inner,
                            &cfg.chain_id,
                            &peer_id,
                            &fast_sync,
                        );
                        (wire, topic_name, "fast-sync-v1", message_id)
                    }
                    OutboundMessage::CompactRelay { .. } => {
                        unreachable!("compact relay sends are consumed before generic publish")
                    }
                    OutboundMessage::GetBlockHeaders(hashes) => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let message_id = format!("sync:get-block-headers:{}", hashes.join(","));
                        let wire = serde_json::to_vec(&NetworkMessage::GetBlockHeaders { chain_id: cfg.chain_id.clone(), hashes });
                        (wire, topic_name, "get-block-headers", message_id)
                    }
                    OutboundMessage::BlockHeaders(headers) => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let message_id = format!("sync:block-headers:{}", headers.iter().map(|h| h.hash.as_str()).collect::<Vec<_>>().join(","));
                        let wire = serde_json::to_vec(&NetworkMessage::BlockHeaders { chain_id: cfg.chain_id.clone(), headers });
                        (wire, topic_name, "block-headers", message_id)
                    }
                    OutboundMessage::GetBlock(hash) => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let message_id = format!("sync:get-block:{hash}");
                        let wire = serde_json::to_vec(&NetworkMessage::GetBlock { chain_id: cfg.chain_id.clone(), hash, request_id: None, requesting_peer_id: None, requested_peer_id: None, request_kind: Some("generic".into()) });
                        (wire, topic_name, "get-block", message_id)
                    }
                    OutboundMessage::GetBlockFrom { peer_id, hash, request_id } => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let message_id = format!("sync:get-block:{request_id}");
                        let wire = serde_json::to_vec(&NetworkMessage::GetBlock { chain_id: cfg.chain_id.clone(), hash, request_id: Some(request_id), requesting_peer_id: None, requested_peer_id: Some(peer_id), request_kind: Some("generic".into()) });
                        (wire, topic_name, "get-block-from", message_id)
                    }
                    OutboundMessage::BlockData { block, request_id, request_hash } => {
                        let topic_name = format!("{}-sync", cfg.chain_id);
                        let message_id = block.as_ref().map(message_id_for_block).unwrap_or_else(|| {
                            request_hash
                                .as_ref()
                                .map(|hash| format!("sync:block-data-missing:{hash}"))
                                .unwrap_or_else(|| "sync:block-data:none".to_string())
                        });
                        let wire = serde_json::to_vec(&NetworkMessage::BlockData { chain_id: cfg.chain_id.clone(), block, request_id, request_hash });
                        (wire, topic_name, "block-data", message_id)
                    }
                };

                    note_swarm_event(&inner, format!("publish-attempt:{topic_name}"));
                    record_publish(&inner, &topic_name, message_kind, &message_id);

                    if let Ok(bytes) = wire {
                        let is_sync = topic_name == format!("{}-sync", cfg.chain_id);
                        let topic = gossipsub::IdentTopic::new(topic_name);
                        let result = swarm.behaviour_mut().gossipsub.publish(topic, bytes);
                        if is_sync {
                            match &result {
                                Ok(_) => sync_no_subscriber_since = None,
                                Err(gossipsub::PublishError::NoPeersSubscribedToTopic) => {
                                    let mut connected = swarm.connected_peers();
                                    let sole_bootstrap = connected.next().copied().filter(|peer| {
                                        connected.next().is_none()
                                            && bootstrap_peers.iter().any(|(configured, _)| configured == peer)
                                    });
                                    observe_sole_bootstrap_sync_failure(
                                        &mut sync_no_subscriber_since,
                                        sole_bootstrap,
                                        std::time::Instant::now(),
                                    );
                                }
                                Err(_) => {}
                            }
                        }
                        if let Err(e) = result {
                            note_swarm_event(&inner, format!("publish-failed:{e}"));
                            if let Some((peer_id, hash, request_id)) = &legacy_getblock_publish {
                                if clear_failed_gossipsub_getblock_publish(
                                    &inner, peer_id, hash, request_id,
                                ) {
                                    note_swarm_event(
                                        &inner,
                                        "legacy-getblock-publish-failed:local-ticket-released",
                                    );
                                }
                            }
                        }
                    } else if let Some((peer_id, hash, request_id)) = &legacy_getblock_publish {
                        // No bytes were sent. Do not fabricate BlockDataMissing.
                        if clear_failed_gossipsub_getblock_publish(
                            &inner, peer_id, hash, request_id,
                        ) {
                            note_swarm_event(
                                &inner,
                                "legacy-getblock-encode-failed:local-ticket-released",
                            );
                        }
                    }
                }
            }
            event = swarm.select_next_some() => {
                match event {
                    SwarmEvent::Behaviour(PulseBehaviourEvent::Gossipsub(gossipsub::Event::Subscribed { peer_id, topic })) => {
                        if let Ok(mut state) = inner.lock() {
                            record_remote_sync_subscription(
                                &mut state, &peer_id, topic.as_str(), true,
                                swarm.is_connected(&peer_id),
                            );
                        }
                        // GetTips sent immediately on ConnectionEstablished can be
                        // rejected before remote Gossipsub has advertised the
                        // chain's -sync topic. Retry ONCE per authenticated
                        // connection after its actual remote subscription.
                        if should_retry_get_tips_on_remote_sync_subscription_v1(
                            &cfg.chain_id,
                            topic.as_str(),
                            swarm.is_connected(&peer_id),
                            tips_refreshed_after_remote_sync_subscription.contains(&peer_id),
                        ) {
                            let inventory = inner.lock().ok().and_then(|mut guard| {
                                current_tip_inventory_for_send(
                                    &mut guard,
                                    &cfg.chain_id,
                                    "GetTips",
                                )
                            });
                            let wire = encode_network_message_for_transport(
                                &inner,
                                &NetworkMessage::GetTips {
                                    chain_id: cfg.chain_id.clone(),
                                    inventory,
                                },
                            );
                            match wire {
                                Ok(bytes) => {
                                    let topic = gossipsub::IdentTopic::new(
                                        format!("{}-sync", cfg.chain_id),
                                    );
                                    match swarm.behaviour_mut().gossipsub.publish(topic, bytes) {
                                        Ok(_) => {
                                            tips_refreshed_after_remote_sync_subscription
                                                .insert(peer_id);
                                            note_swarm_event(
                                                &inner,
                                                format!("remote-sync-subscription-gettips-published:{peer_id}"),
                                            );
                                        }
                                        Err(error) => {
                                            note_swarm_event(
                                                &inner,
                                                format!("remote-sync-subscription-gettips-publish-failed:{peer_id}:{error}"),
                                            );
                                        }
                                    }
                                }
                                Err(error) => {
                                    note_swarm_event(
                                        &inner,
                                        format!("remote-sync-subscription-gettips-encode-failed:{peer_id}:{error}"),
                                    );
                                }
                            }
                        }
                    }
                    SwarmEvent::Behaviour(PulseBehaviourEvent::Gossipsub(gossipsub::Event::Unsubscribed { peer_id, topic })) => {
                        if let Ok(mut state) = inner.lock() {
                            record_remote_sync_subscription(
                                &mut state, &peer_id, topic.as_str(), false,
                                swarm.is_connected(&peer_id),
                            );
                        }
                    }
                    SwarmEvent::Behaviour(PulseBehaviourEvent::Gossipsub(gossipsub::Event::Message { propagation_source, message_id, message })) => {
                        // Keep two identities distinct: message.source is the original author used
                        // for anti-spam/reputation accounting, while propagation_source is the
                        // authenticated direct neighbour used for Protocol-v2 session authorization.
                        let source_peer = message.source.as_ref().map(|peer| peer.to_string());
                        let transport_peer = propagation_source.to_string();
                        let marks = GossipDispatchMarks::take(&inner);
                        dispatch_network_message_with_transport_peer(
                            &cfg.chain_id,
                            &message.data,
                            source_peer.as_deref(),
                            Some(transport_peer.as_str()),
                            &inner,
                            &inbound_tx,
                        );
                        // Every held message must be reported, or gossipsub keeps it.
                        let acceptance = marks.relay_verdict(&inner);
                        let _ = swarm.behaviour_mut().gossipsub.report_message_validation_result(
                            &message_id,
                            &propagation_source,
                            acceptance,
                        );
                    }
                    SwarmEvent::Behaviour(PulseBehaviourEvent::Ping(event)) => {
                        note_swarm_event(&inner, format!("ping:{event:?}"));
                    }
                    SwarmEvent::Behaviour(PulseBehaviourEvent::DirectGetblock(event)) => {
                        // Summarize BEFORE consuming the move-only ResponseChannel.
                        // No raw untrusted 8MiB payload is written to logs.
                        let sanitized = summarize_unapproved_direct_getblock_event_v1(&event);
                        match event {
                            request_response::Event::Message {
                                peer,
                                message: request_response::Message::Request {
                                    request, channel, ..
                                },
                                ..
                            } => {
                                // Dormant with ProtocolSupport::Outbound. A future
                                // reviewed inbound switch will only create tickets
                                // with the actual authenticated Noise peer identity.
                                match direct_getblock_response_channels.accept(
                                    &request,
                                    &peer,
                                    channel,
                                    std::time::Instant::now(),
                                ) {
                                    Ok(ticket) => {
                                        if inbound_tx.send(
                                            InboundEvent::AuthenticatedDirectGetBlockRequest {
                                                ticket,
                                            },
                                        ).is_err() {
                                            direct_getblock_response_channels
                                                .peer_disconnected(&peer);
                                        }
                                    }
                                    Err(error) => {
                                        note_swarm_event(
                                            &inner,
                                            format!("direct-getblock-inbound-rejected:{error:?}"),
                                        );
                                    }
                                }
                            }
                            request_response::Event::Message {
                                peer,
                                message: request_response::Message::Response {
                                    request_id, response,
                                },
                                ..
                            } => {
                                if DIRECT_GETBLOCK_LIVE_REQUESTS_ENABLED {
                                    match direct_getblock_bindings.deliver_bound_response_to_daemon(
                                        &request_id,
                                        &peer,
                                        &response,
                                        std::time::Instant::now(),
                                    ) {
                                        Ok(event) => {
                                            if inbound_tx.send(event).is_err() {
                                                note_swarm_event(
                                                    &inner,
                                                    "direct-getblock-daemon-channel-closed",
                                                );
                                            }
                                        }
                                        Err(error) => {
                                            note_swarm_event(
                                                &inner,
                                                format!("direct-getblock-response-rejected:{error:?}"),
                                            );
                                        }
                                    }
                                } else {
                                    // Default OFF: do not admit received blocks
                                    // from an unapproved production request path.
                                    let _ = direct_getblock_bindings.accept_response(
                                        &request_id, &peer, &response, std::time::Instant::now(),
                                    );
                                }
                            }
                            request_response::Event::OutboundFailure { peer, request_id, .. } => {
                                if DIRECT_GETBLOCK_LIVE_REQUESTS_ENABLED {
                                    match direct_getblock_bindings
                                        .outbound_failure_with_local_request(&request_id, &peer)
                                    {
                                        Ok(Some(original)) => {
                                            if !clear_failed_noise_getblock_local_request(
                                                &inner, &original,
                                            ) {
                                                note_swarm_event(
                                                    &inner,
                                                    "direct-getblock-failure:local-ticket-already-gone",
                                                );
                                            }
                                        }
                                        Ok(None) => {
                                            note_swarm_event(
                                                &inner,
                                                "direct-getblock-failure:no-daemon-local-ticket",
                                            );
                                        }
                                        Err(error) => {
                                            note_swarm_event(
                                                &inner,
                                                format!("direct-getblock-failure-rejected:{error:?}"),
                                            );
                                        }
                                    }
                                } else {
                                    // Hard OFF: preserve the previous dormant cleanup path.
                                    let _ = direct_getblock_bindings.outbound_failure(
                                        &request_id, &peer,
                                    );
                                }
                            }
                            _ => {}
                        }
                        note_swarm_event(&inner, sanitized);
                    }
                    SwarmEvent::ConnectionEstablished { peer_id, endpoint, .. } => {
                        sync_no_subscriber_since = None;
                        let direction = connection_direction_from_endpoint_debug(&format!("{endpoint:?}"));
                        note_swarm_event(&inner, format!("peer-connected:{direction}:{peer_id}"));
                        handle_connection_established(&inner, &mut pending_bootnode_dials, &peer_id, direction);
                        let topic = gossipsub::IdentTopic::new(format!("{}-sync", cfg.chain_id));
                        if let Ok(bytes) = encode_network_message_for_transport(&inner, &NetworkMessage::GetTips {
                            chain_id: cfg.chain_id.clone(),
                            inventory: inner
                                .lock()
                                .ok()
                                .and_then(|mut guard| {
                                    current_tip_inventory_for_send(
                                        &mut guard,
                                        &cfg.chain_id,
                                        "GetTips",
                                    )
                                }),
                        }) {
                            note_swarm_event(&inner, format!("startup-tip-exchange:{peer_id}"));
                            if let Err(error) = swarm.behaviour_mut().gossipsub.publish(topic, bytes) {
                                note_swarm_event(
                                    &inner,
                                    format!("startup-tip-exchange-publish-failed:{peer_id}:{error}"),
                                );
                            }
                        }
                        let _ = inbound_tx.send(InboundEvent::PeerConnected(peer_id.to_string()));
                    }
                    SwarmEvent::ConnectionClosed { peer_id, endpoint, cause, .. } => {
                        sync_no_subscriber_since = None;
                        let direction = connection_direction_from_endpoint_debug(&format!("{endpoint:?}"));
                        note_swarm_event(&inner, format!("peer-disconnected:{direction}:{peer_id}"));
                        let reason = format!("swarm-connection-closed:{cause:?}");
                        let should_mark_disconnected = handle_connection_closed(
                            &inner,
                            &mut pending_bootnode_dials,
                            &mut bootnode_next_redial_at,
                            &mut bootnode_redial_backoff_secs,
                            &peer_id,
                            reason,
                            direction,
                        );
                        if should_mark_disconnected {
                            tips_refreshed_after_remote_sync_subscription.remove(&peer_id);
                            if let Ok(mut state) = inner.lock() {
                                forget_remote_sync_subscription_on_final_disconnect(&mut state, &peer_id);
                            }
                            // Only the LAST authenticated connection may cancel
                            // the peer's request-response slots.
                            direct_getblock_bindings.last_connection_closed(&peer_id);
                            direct_getblock_response_channels.peer_disconnected(&peer_id);
                            let peer_key = peer_id.to_string();
                            register_peer_result(&inner, &peer_key, false);
                            let _ = inbound_tx.send(InboundEvent::PeerDisconnected(peer_key));
                        }
                    }
                    SwarmEvent::OutgoingConnectionError { peer_id, error, .. } => {
                        if let Some(peer_id) = peer_id {
                            let should_mark_failed = handle_outgoing_connection_error(
                                &inner,
                                &mut pending_bootnode_dials,
                                &peer_id,
                                &error.to_string(),
                            );
                            if should_mark_failed {
                                register_peer_result(&inner, &peer_id.to_string(), false);
                            }
                        }
                        note_swarm_event(&inner, format!("outgoing-connection-error:{error}"));
                    }
                    SwarmEvent::NewListenAddr { address, .. } => {
                        note_swarm_event(&inner, format!("listening:{address}"));
                        if let Ok(mut guard) = inner.lock() {
                            if !guard.listening.iter().any(|item| item == &address.to_string()) {
                                guard.listening.push(address.to_string());
                            }
                        }
                    }
                    other => {
                        if let SwarmEvent::IncomingConnectionError { send_back_addr, error, .. } = &other {
                            if let Ok(mut guard) = inner.lock() {
                                let peer_key = send_back_addr.to_string();
                                guard.last_incoming_connection_error_peer = Some(peer_key.clone());
                                guard.last_dial_error = Some(error.to_string());
                                record_peer_lifecycle_event(&mut guard, "incoming_connection_error");
                                record_peer_error(&mut guard, &peer_key, "incoming_connection_error", error.to_string(), now_unix());
                                guard.peer_connection_final_state.insert(
                                    peer_key.clone(),
                                    PeerConnectionFinalState {
                                        peer_id: peer_key.clone(),
                                        direction: "inbound".to_string(),
                                        state: "error".to_string(),
                                        active_connections: 0,
                                        last_event_unix: Some(now_unix()),
                                        last_error: Some(error.to_string()),
                                        last_disconnect_reason: None,
                                    },
                                );
                            }
                        }
                        note_swarm_event(&inner, format!("swarm:{other:?}"));
                    }
                }
            }
            _ = authenticated_tip_refresh_tick.tick() => {
                // An authenticated Noise connection alone is insufficient.
                // Publish ONLY while at least one connected remote peer has
                // advertised its actual Gossipsub -sync topic subscription.
                let allowed = inner.lock().ok().is_some_and(|state| {
                    authenticated_periodic_tip_refresh_allowed(
                        &state.remote_sync_subscribed_peers,
                        |peer| peer.parse::<PeerId>().is_ok_and(|id| swarm.is_connected(&id)),
                    )
                });
                if allowed {
                    let inventory = inner.lock().ok().and_then(|mut guard| {
                        periodic_authenticated_get_tips_inventory(
                            &mut guard,
                            &cfg.chain_id,
                            now_unix(),
                        )
                    });
                    if let Some(inventory) = inventory {
                        match encode_network_message_for_transport(
                            &inner,
                            &NetworkMessage::GetTips {
                                chain_id: cfg.chain_id.clone(),
                                inventory: Some(inventory),
                            },
                        ) {
                            Ok(bytes) => {
                                let topic = gossipsub::IdentTopic::new(
                                    format!("{}-sync", cfg.chain_id),
                                );
                                match swarm.behaviour_mut().gossipsub.publish(topic, bytes) {
                                    Ok(_) => note_swarm_event(
                                        &inner,
                                        "authenticated-periodic-gettips-published",
                                    ),
                                    Err(error) => note_swarm_event(
                                        &inner,
                                        format!("authenticated-periodic-gettips-publish-failed:{error}"),
                                    ),
                                }
                            }
                            Err(error) => note_swarm_event(
                                &inner,
                                format!("authenticated-periodic-gettips-encode-failed:{error}"),
                            ),
                        }
                    } else {
                        note_swarm_event(&inner, "authenticated-periodic-gettips-no-fresh-inventory");
                    }
                }
            }
            _ = bootnode_redial_tick.tick() => {
                let sync_topic = gossipsub::IdentTopic::new(format!("{}-sync", cfg.chain_id));
                let sync_topic_hash = sync_topic.hash();
                let has_sync_subscriber = swarm.behaviour().gossipsub.all_peers().any(
                    |(peer, topics)| swarm.is_connected(peer) && topics.contains(&&sync_topic_hash),
                );
                if has_sync_subscriber {
                    sync_no_subscriber_since = None;
                }
                let connected = swarm.connected_peers().copied().collect::<Vec<_>>();
                let sole_bootstrap = connected.first().copied().filter(|peer| {
                    connected.len() == 1
                        && bootstrap_peers.iter().any(|(configured, _)| configured == peer)
                });
                if sync_no_subscriber_since
                    .as_ref()
                    .is_some_and(|(observed, _)| Some(*observed) != sole_bootstrap)
                {
                    sync_no_subscriber_since = None;
                }
                if let (Some((_, since)), Some(peer)) = (sync_no_subscriber_since, sole_bootstrap) {
                    if sole_bootstrap_sync_repair_due(
                        since.elapsed().as_secs(),
                        last_sync_subscription_repair.map(|last| last.elapsed().as_secs()),
                        connected.len(),
                        true,
                        has_sync_subscriber,
                    ) {
                        // Rate-limit even a failed disconnect. The ordinary final
                        // disconnect path owns ticket cleanup and bootstrap redial.
                        last_sync_subscription_repair = Some(std::time::Instant::now());
                        sync_no_subscriber_since = None;
                        note_swarm_event(
                            &inner,
                            format!("sole-bootstrap-sync-subscription-repair:{peer}"),
                        );
                        if swarm.disconnect_peer_id(peer).is_err() {
                            note_swarm_event(
                                &inner,
                                format!("sole-bootstrap-sync-subscription-repair-failed:{peer}"),
                            );
                        }
                    }
                }
                // A stalled transport event loop cannot retain pending tickets
                // beyond the eight-second direct GetBlock budget.
                direct_getblock_bindings.expire(std::time::Instant::now());
                direct_getblock_response_channels.expire(std::time::Instant::now());
                if let Ok(mut guard) = inner.lock() {
                    refresh_connected_peers_from_health(&mut guard);
                    enforce_connectivity_aware_cooldown_floor(&mut guard, now_unix());
                }
                for (peer_id, addr) in &bootstrap_peers {
                    let now = now_unix();
                    if pending_bootnode_dials.contains(peer_id) {
                        let stale_pending = inner
                            .lock()
                            .ok()
                            .and_then(|guard| guard.pending_bootnode_dial_started_at.get(&peer_id.to_string()).copied())
                            .map(|started| now.saturating_sub(started) >= 5)
                            .unwrap_or(false);
                        if stale_pending {
                            pending_bootnode_dials.remove(peer_id);
                            if let Ok(mut guard) = inner.lock() {
                                guard.pending_bootnode_dials.remove(&peer_id.to_string());
                                guard.pending_bootnode_dial_started_at.remove(&peer_id.to_string());
                                guard.peer_zero_reconnect_pending.remove(&peer_id.to_string());
                                guard.last_peer_reconnect_blocked_reason = Some("stale_pending_bootnode_dial_released".to_string());
                            }
                            note_swarm_event(&inner, format!("reconnect-retry:stale-bootnode-dial-pending:{peer_id}"));
                        } else {
                            if let Ok(mut guard) = inner.lock() {
                                guard.last_peer_reconnect_blocked_reason = Some("dial_in_progress".to_string());
                            }
                            note_swarm_event(&inner, format!("reconnect-skipped:bootnode-dial-pending:{peer_id}"));
                            continue;
                        }
                    }
                    let peer_key = peer_id.to_string();
                    let should_force_bootnode_redial = inner
                        .lock()
                        .ok()
                        .map(|guard| should_force_bootnode_redial_for_peer(&guard, &peer_key))
                        .unwrap_or(false);
                    let isolated_without_peers = should_force_bootnode_redial;

                    if should_force_bootnode_redial {
                        bootnode_next_redial_at.insert(*peer_id, now);
                        if let Ok(mut guard) = inner.lock() {
                            guard.bootnode_next_redial_at.insert(peer_id.to_string(), now);
                            guard.bootnode_redial_backoff_secs
                                .entry(peer_id.to_string())
                                .or_insert(1);
                        }
                        note_swarm_event(
                            &inner,
                            format!("reconnect-forced:isolated-bootnode-redial-due:{peer_id}"),
                        );
                    }
                    let active = inner
                        .lock()
                        .ok()
                        .and_then(|guard| guard.active_connections.get(&peer_id.to_string()).copied())
                        .unwrap_or(0);
                    if active > 0 && !isolated_without_peers {
                        bootnode_next_redial_at.remove(peer_id);
                        bootnode_redial_backoff_secs.insert(*peer_id, 1);
                        if let Ok(mut guard) = inner.lock() {
                            guard.bootnode_next_redial_at.remove(&peer_id.to_string());
                            guard.bootnode_redial_backoff_secs.insert(peer_id.to_string(), 1);
                        }
                        continue;
                    }
                    if active > 0 && isolated_without_peers {
                        note_swarm_event(
                            &inner,
                            format!("reconnect-forced:bootnode-stale-active-connection:{peer_id}"),
                        );
                    }
                    let local_next_redial_at = bootnode_next_redial_at.get(peer_id).copied().unwrap_or(0);
                    let exposed_next_redial_at = inner
                        .lock()
                        .ok()
                        .and_then(|guard| guard.bootnode_next_redial_at.get(&peer_id.to_string()).copied())
                        .unwrap_or(0);
                    let redial_due =
                        isolated_without_peers || local_next_redial_at <= now || exposed_next_redial_at <= now;
                    if !redial_due {
                        continue;
                    }
                    record_bootnode_reconnect_schedule(&inner, peer_id, now);
                    note_swarm_event(&inner, format!("reconnect-scheduled:bootnode:{peer_id}:{addr}"));
                    note_swarm_event(&inner, format!("dial-attempt:redial:{peer_id}:{addr}"));
                    if let Err(e) = swarm.dial(addr.clone()) {
                        let current = bootnode_redial_backoff_secs.get(peer_id).copied().unwrap_or(1);
                        let next = (current.saturating_mul(2)).min(10);
                        bootnode_redial_backoff_secs.insert(*peer_id, next);
                        bootnode_next_redial_at.insert(*peer_id, now.saturating_add(current.max(1)));
                        if let Ok(mut guard) = inner.lock() {
                            guard.bootnode_redial_backoff_secs.insert(peer_id.to_string(), next);
                            guard.bootnode_next_redial_at.insert(peer_id.to_string(), now.saturating_add(current.max(1)));
                            guard.bootnode_redial_failures = guard.bootnode_redial_failures.saturating_add(1);
                            guard.peer_zero_reconnect_pending.remove(&peer_id.to_string());
                            guard.last_peer_reconnect_blocked_reason = Some("dial_failed".to_string());
                            guard.last_bootnode_dial_error = Some(e.to_string());
                        }
                        note_swarm_event(&inner, format!("dial-failure:redial:{peer_id}:{e}"));
                    } else {
                        if let Ok(mut guard) = inner.lock() {
                            pending_bootnode_dials.insert(*peer_id);
                            bootnode_redial_backoff_secs.insert(*peer_id, 1);
                            bootnode_next_redial_at.insert(*peer_id, now.saturating_add(1));
                            guard.pending_bootnode_dials.insert(peer_id.to_string());
                            guard.pending_bootnode_dial_started_at.insert(peer_id.to_string(), now);
                            guard.bootnode_redial_backoff_secs.insert(peer_id.to_string(), 1);
                            guard.bootnode_next_redial_at.insert(peer_id.to_string(), now.saturating_add(1));
                            guard.bootnode_redial_successes =
                                guard.bootnode_redial_successes.saturating_add(1);
                        }
                        note_swarm_event(&inner, format!("dial-success:redial:{peer_id}"));
                    }
                }
            }
            else => break,
        }
    }
}

async fn run_libp2p_skeleton_runtime(
    cfg: Libp2pConfig,
    local_peer_id: PeerId,
    topics: Vec<gossipsub::IdentTopic>,
    inner: Arc<Mutex<InnerState>>,
    outbound_rx: mpsc::UnboundedReceiver<OutboundMessage>,
    inbound_tx: InboundSender,
) {
    run_libp2p_runtime(cfg, local_peer_id, topics, inner, outbound_rx, inbound_tx).await;
}

impl Libp2pHandle {
    fn queue_sync_message_with_policy(
        &self,
        msg: OutboundMessage,
        kind: &str,
        fail_on_backpressure: bool,
    ) -> Result<(), PulseError> {
        let block_lane = matches!(
            &msg,
            OutboundMessage::InvBlock(_)
                | OutboundMessage::CompactRelayReconstructedBlock { .. }
                | OutboundMessage::GetHeaders { .. }
                | OutboundMessage::GetHeadersFrom { .. }
                | OutboundMessage::Headers(_)
                | OutboundMessage::HeadersTo { .. }
                | OutboundMessage::GetBlockHeaders(_)
                | OutboundMessage::BlockHeaders(_)
                | OutboundMessage::GetBlock(_)
                | OutboundMessage::GetBlockFrom { .. }
                | OutboundMessage::DirectGetBlockAcceptedSnapshot { .. }
                | OutboundMessage::BlockData { .. }
        );
        {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
            if queue_backpressure_reject(&mut inner, "outbound_queue_backpressure_sync") {
                if fail_on_backpressure {
                    return Err(PulseError::Internal(format!(
                        "{kind} rejected by outbound queue backpressure"
                    )));
                }
                return Ok(());
            }
            inner.queued_messages += 1;
            if block_lane {
                inner.queued_block_messages += 1;
            } else {
                inner.queued_non_block_messages += 1;
            }
            inner.last_message_kind = Some(kind.to_string());
            track_queue_depth_on_enqueue(&mut inner);
        }
        if let Err(error) = self.outbound_tx.send(msg) {
            if let Ok(mut inner) = self.inner.lock() {
                inner.queued_messages = inner.queued_messages.saturating_sub(1);
                if block_lane {
                    inner.queued_block_messages = inner.queued_block_messages.saturating_sub(1);
                } else {
                    inner.queued_non_block_messages =
                        inner.queued_non_block_messages.saturating_sub(1);
                }
            }
            return Err(PulseError::Internal(format!("p2p send failed: {error}")));
        }
        Ok(())
    }

    /// Enqueue a generic GetBlock for `hash` and register the hash as
    /// requested, in one critical section of the state lock. Queue admission,
    /// registration, the non-blocking send on the unbounded outbound channel
    /// and any rollback all happen before the lock is released, so no inbound
    /// dispatch or other request can observe or change the registration in
    /// between. Queue accounting matches `queue_sync_message_with_policy` in
    /// required mode (GetBlock is a block-lane message); it is inlined rather
    /// than called because that helper takes the same lock.
    fn enqueue_generic_getblock(
        &self,
        hash: &PulseHash,
        now: u64,
        register: bool,
    ) -> Result<Option<u64>, PulseError> {
        const KIND: &str = "get-block-broadcast";
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        if queue_backpressure_reject(&mut inner, "outbound_queue_backpressure_sync") {
            return Err(PulseError::Internal(format!(
                "{KIND} rejected by outbound queue backpressure"
            )));
        }
        inner.queued_messages += 1;
        inner.queued_block_messages += 1;
        inner.last_message_kind = Some(KIND.to_string());
        track_queue_depth_on_enqueue(&mut inner);
        // Only dependency requests register. Unregistered requests never
        // touch an existing registration, so retrying or re-announcing a
        // hash neither upgrades nor refreshes it. Non-canonical hashes are
        // sent but never registered, so their answers stay budgeted.
        let registration = (register && is_canonical_digest_hex(hash)).then(|| {
            let previous = inner.generic_getblock_registrations.get(hash).copied();
            let id = record_generic_getblock_request(&mut inner, hash, now);
            (previous, id)
        });
        if let Err(error) = self
            .outbound_tx
            .send(OutboundMessage::GetBlock(hash.clone()))
        {
            inner.queued_messages = inner.queued_messages.saturating_sub(1);
            inner.queued_block_messages = inner.queued_block_messages.saturating_sub(1);
            if let Some((previous, _)) = registration {
                restore_generic_getblock_record(&mut inner, hash, previous, now);
            }
            return Err(PulseError::Internal(format!("p2p send failed: {error}")));
        }
        inner.getblock_requests_sent_total = inner.getblock_requests_sent_total.saturating_add(1);
        let committed = registration.and_then(|(_, id)| id);
        if committed.is_some() {
            inner.generic_getblock_registrations_committed_total = inner
                .generic_getblock_registrations_committed_total
                .saturating_add(1);
        }
        Ok(committed)
    }

    fn queue_sync_message(&self, msg: OutboundMessage, kind: &str) -> Result<(), PulseError> {
        self.queue_sync_message_with_policy(msg, kind, false)
    }

    fn queue_sync_message_required(
        &self,
        msg: OutboundMessage,
        kind: &str,
    ) -> Result<(), PulseError> {
        self.queue_sync_message_with_policy(msg, kind, true)
    }
}

impl P2pHandle for Libp2pHandle {
    fn send_protocol_sync_v1(
        &self,
        peer_id: &str,
        wire: &ProtocolSyncWireV1,
    ) -> Result<(), PulseError> {
        {
            let inner = self
                .inner
                .lock()
                .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
            validate_protocol_sync_send(&inner, peer_id, wire)?;
        }
        self.queue_sync_message(
            OutboundMessage::ProtocolSync {
                peer_id: peer_id.to_string(),
                wire: wire.clone(),
            },
            "protocol-sync-v1",
        )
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
        {
            let inner = self
                .inner
                .lock()
                .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
            validate_fast_sync_send(&inner, peer_id, wire)?;
        }
        self.queue_sync_message(
            OutboundMessage::FastSync {
                peer_id: peer_id.to_string(),
                wire: wire.clone(),
            },
            "fast-sync-v1",
        )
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
        {
            let inner = self
                .inner
                .lock()
                .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
            validate_compact_relay_send(&inner, peer_id, wire)?;
        }
        self.queue_sync_message_required(
            OutboundMessage::CompactRelay {
                peer_id: peer_id.to_string(),
                wire: wire.clone(),
            },
            "compact-relay-v1",
        )
    }

    fn submit_reconstructed_compact_block_v1(
        &self,
        peer_id: &str,
        block: &Block,
    ) -> Result<(), PulseError> {
        self.queue_sync_message_required(
            OutboundMessage::CompactRelayReconstructedBlock {
                peer_id: peer_id.to_string(),
                block: block.clone(),
            },
            "compact-relay-reconstructed-block",
        )
    }

    fn send_compact_relay_full_block_fallback_v1(
        &self,
        request_hash: &PulseHash,
        block: Option<&Block>,
    ) -> Result<(), PulseError> {
        self.queue_sync_message_required(
            OutboundMessage::BlockData {
                block: block.cloned(),
                request_id: None,
                request_hash: Some(request_hash.clone()),
            },
            "compact-relay-full-block-fallback",
        )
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
        {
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
            if queue_backpressure_reject(&mut inner, "outbound_queue_backpressure_tx") {
                return Ok(());
            }
            record_outbound_tx_relay(&mut inner, &tx_id, now_unix());
            inner.known_txids.insert(tx.txid.clone());
            inner.queued_messages += 1;
            inner.queued_non_block_messages += 1;
            track_queue_depth_on_enqueue(&mut inner);
        }
        self.outbound_tx
            .send(OutboundMessage::Transaction(tx.clone()))
            .map_err(|e| PulseError::Internal(format!("p2p send failed: {e}")))
    }

    fn broadcast_block(&self, block: &Block) -> Result<(), PulseError> {
        let block_id = message_id_for_block(block);
        let relay_now = now_unix();
        let (outbound, previous_seen, previous_recovery_generation, recovery_admission) = {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
            let previous_seen = inner.outbound_block_seen_at_unix.get(&block_id).copied();
            let previous_recovery_generation = inner
                .outbound_block_recovery_relay_generation
                .get(&block_id)
                .copied();
            let recovery_admission = previous_seen.is_some_and(|last_seen| {
                relay_now.saturating_sub(last_seen) <= BLOCK_OUTBOUND_DEDUP_WINDOW_SECS
            });
            if !should_relay_outbound_block(&mut inner, &block_id, relay_now) {
                note_drop_reason(&mut inner, "duplicate_block_outbound".into());
                return Ok(());
            }

            let compact_plan = plan_automatic_compact_block_relay_v1(&inner, block);
            inner.known_block_hashes.insert(block.hash.clone());
            inner.queued_messages += 1;
            inner.queued_block_messages += 1;
            track_queue_depth_on_enqueue(&mut inner);

            let outbound = match compact_plan {
                Some((peer_ids, wire)) => OutboundMessage::CompactRelayBlockBatch {
                    peer_ids,
                    wire,
                    fallback_block: block.clone(),
                },
                None => OutboundMessage::Block(block.clone()),
            };
            (
                outbound,
                previous_seen,
                previous_recovery_generation,
                recovery_admission,
            )
        };

        if let Err(error) = self.outbound_tx.send(outbound) {
            if let Ok(mut inner) = self.inner.lock() {
                inner.queued_messages = inner.queued_messages.saturating_sub(1);
                inner.queued_block_messages = inner.queued_block_messages.saturating_sub(1);
                match previous_seen {
                    Some(seen_at) => {
                        inner
                            .outbound_block_seen_at_unix
                            .insert(block_id.clone(), seen_at);
                    }
                    None => {
                        inner.outbound_block_seen_at_unix.remove(&block_id);
                    }
                }
                if recovery_admission {
                    inner.block_outbound_recovery_relayed =
                        inner.block_outbound_recovery_relayed.saturating_sub(1);
                    inner.recovery_rebroadcast_budget_used =
                        inner.recovery_rebroadcast_budget_used.saturating_sub(1);
                    match previous_recovery_generation {
                        Some(generation) => {
                            inner
                                .outbound_block_recovery_relay_generation
                                .insert(block_id.clone(), generation);
                        }
                        None => {
                            inner
                                .outbound_block_recovery_relay_generation
                                .remove(&block_id);
                        }
                    }
                } else {
                    inner.block_outbound_first_seen_relayed =
                        inner.block_outbound_first_seen_relayed.saturating_sub(1);
                }
            }
            return Err(PulseError::Internal(format!("p2p send failed: {error}")));
        }
        Ok(())
    }

    fn request_tips(&self) -> Result<(), PulseError> {
        self.queue_sync_message(OutboundMessage::GetTips, "get-tips")
    }

    fn send_tips(&self, tips: &[PulseHash]) -> Result<(), PulseError> {
        self.queue_sync_message(OutboundMessage::Tips(tips.to_vec()), "tips")
    }

    fn request_block_headers(&self, hashes: &[PulseHash]) -> Result<(), PulseError> {
        self.queue_sync_message(
            OutboundMessage::GetBlockHeaders(hashes.to_vec()),
            "get-block-headers",
        )
    }

    fn send_block_headers(&self, headers: &[BlockHeaderAnnouncement]) -> Result<(), PulseError> {
        self.queue_sync_message(
            OutboundMessage::BlockHeaders(headers.to_vec()),
            "block-headers",
        )
    }

    fn request_block_broadcast(&self, hash: &PulseHash) -> Result<(), PulseError> {
        // A direct Noise request must never silently degrade to gossip.
        // Reject before queuing or incrementing request metrics.
        enforce_getblock_legacy_broadcast_policy(DIRECT_GETBLOCK_LIVE_REQUESTS_ENABLED)?;
        self.enqueue_generic_getblock(hash, now_unix(), false)
            .map(|_| ())
    }

    fn request_block_for_dependency(&self, hash: &PulseHash) -> Result<Option<u64>, PulseError> {
        enforce_getblock_legacy_broadcast_policy(DIRECT_GETBLOCK_LIVE_REQUESTS_ENABLED)?;
        self.enqueue_generic_getblock(hash, now_unix(), true)
    }

    fn release_generic_getblock(&self, hash: &PulseHash, id: u64) -> Result<(), PulseError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
        if inner
            .generic_getblock_registrations
            .get(hash)
            .is_some_and(|registration| registration.id == id)
        {
            inner.generic_getblock_registrations.remove(hash);
            inner.generic_getblock_released_total =
                inner.generic_getblock_released_total.saturating_add(1);
        }
        Ok(())
    }

    fn request_block_from(
        &self,
        peer_id: &str,
        hash: &PulseHash,
    ) -> Result<PeerAddressedBlockRequest, PulseError> {
        let sent_at = now_unix();
        let request_id;
        {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
            if inner.active_connections.get(peer_id).copied().unwrap_or(0) == 0 {
                inner.peer_addressed_getblock_transport_error_total = inner
                    .peer_addressed_getblock_transport_error_total
                    .saturating_add(1);
                return Err(PulseError::Internal(format!(
                    "peer {peer_id} is not a direct request-capable session"
                )));
            }
            // The same peer/hash can be requested multiple times within one
            // second. Allocate a unique local ID WHILE holding the request
            // book mutex; never overwrite an older in-flight correlation slot.
            request_id = reserve_peer_addressed_getblock_local_request_id(
                &mut inner, peer_id, hash, sent_at,
            )?;
            inner.getblock_requests_sent_total =
                inner.getblock_requests_sent_total.saturating_add(1);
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
        }
        if let Err(error) = self.queue_sync_message_required(
            OutboundMessage::GetBlockFrom {
                peer_id: peer_id.to_string(),
                hash: hash.clone(),
                request_id: request_id.clone(),
            },
            "get-block-from",
        ) {
            if let Ok(mut inner) = self.inner.lock() {
                inner.outstanding_getblock_requests.remove(&request_id);
                inner.getblock_requests_sent_total =
                    inner.getblock_requests_sent_total.saturating_sub(1);
                inner.peer_addressed_getblock_sent_total =
                    inner.peer_addressed_getblock_sent_total.saturating_sub(1);
                inner.peer_addressed_getblock_transport_error_total = inner
                    .peer_addressed_getblock_transport_error_total
                    .saturating_add(1);
            }
            return Err(error);
        }
        Ok(PeerAddressedBlockRequest {
            request_id,
            requested_peer_id: peer_id.to_string(),
            block_hash: hash.clone(),
            sent_at,
        })
    }

    fn announce_block_inventory(&self, hashes: &[PulseHash]) -> Result<(), PulseError> {
        {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
            for hash in hashes {
                inner.known_block_hashes.insert(hash.clone());
            }
            inner.headers_announced = inner.headers_announced.saturating_add(hashes.len() as u64);
        }
        self.queue_sync_message(OutboundMessage::InvBlock(hashes.to_vec()), "inv-block")
    }

    fn request_headers(
        &self,
        locator: &[PulseHash],
        stop_hash: Option<&PulseHash>,
        limit: usize,
    ) -> Result<(), PulseError> {
        {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
            inner.header_requests_sent = inner.header_requests_sent.saturating_add(1);
        }
        self.queue_sync_message(
            OutboundMessage::GetHeaders {
                locator: locator.to_vec(),
                stop_hash: stop_hash.cloned(),
                limit,
            },
            "get-headers",
        )
    }

    fn request_headers_from(
        &self,
        peer_id: &str,
        request_id: &str,
        locator: &[PulseHash],
        stop_hash: Option<&PulseHash>,
        limit: usize,
    ) -> Result<(), PulseError> {
        {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
            if inner.active_connections.get(peer_id).copied().unwrap_or(0) == 0 {
                return Err(PulseError::Internal(format!(
                    "peer {peer_id} is not a direct request-capable session"
                )));
            }
            inner.header_requests_sent = inner.header_requests_sent.saturating_add(1);
        }
        self.queue_sync_message_required(
            OutboundMessage::GetHeadersFrom {
                peer_id: peer_id.to_string(),
                request_id: request_id.to_string(),
                locator: locator.to_vec(),
                stop_hash: stop_hash.cloned(),
                limit,
            },
            "get-headers-from",
        )
    }

    fn send_headers(&self, headers: &[HeaderInventory]) -> Result<(), PulseError> {
        {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
            inner.headers_sent = inner.headers_sent.saturating_add(headers.len() as u64);
        }
        self.queue_sync_message(OutboundMessage::Headers(headers.to_vec()), "headers")
    }

    fn send_headers_to(
        &self,
        peer_id: &str,
        request_id: &str,
        headers: &[HeaderInventory],
    ) -> Result<(), PulseError> {
        {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| PulseError::Internal("p2p lock poisoned".into()))?;
            if inner.active_connections.get(peer_id).copied().unwrap_or(0) == 0 {
                return Err(PulseError::Internal(format!(
                    "peer {peer_id} is not a direct request-capable session"
                )));
            }
            inner.headers_sent = inner.headers_sent.saturating_add(headers.len() as u64);
        }
        self.queue_sync_message_required(
            OutboundMessage::HeadersTo {
                peer_id: peer_id.to_string(),
                request_id: request_id.to_string(),
                headers: headers.to_vec(),
            },
            "headers-to",
        )
    }

    fn send_block_data(
        &self,
        request_hash: Option<&PulseHash>,
        block: Option<&Block>,
    ) -> Result<(), PulseError> {
        self.send_block_data_with_request_id(None, request_hash, block)
    }

    fn respond_authenticated_direct_getblock_snapshot(
        &self,
        ticket: &DirectGetBlockInboundTicketV1,
        snapshot: DirectGetBlockAcceptedSnapshotV1,
    ) -> Result<(), PulseError> {
        if ticket.local_token == 0 || ticket.block_hash != snapshot.requested_hash() {
            return Err(PulseError::Internal(
                "invalid authenticated direct GetBlock daemon handoff".into(),
            ));
        }
        self.queue_sync_message_required(
            OutboundMessage::DirectGetBlockAcceptedSnapshot {
                ticket: ticket.clone(),
                snapshot,
            },
            "direct-getblock-accepted-snapshot",
        )
    }

    fn send_block_data_with_request_id(
        &self,
        request_id: Option<&str>,
        request_hash: Option<&PulseHash>,
        block: Option<&Block>,
    ) -> Result<(), PulseError> {
        self.queue_sync_message(
            OutboundMessage::BlockData {
                block: block.cloned(),
                request_id: request_id.map(str::to_string),
                request_hash: request_hash
                    .cloned()
                    .or_else(|| block.map(|block| block.hash.clone())),
            },
            "block-data",
        )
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
            p2p_identity_path: None,
            p2p_identity_loaded_existing: false,
            p2p_identity_created_new: false,
            p2p_peer_id_changed_since_previous_start: false,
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

pub fn build_p2p_stack(mode: P2pMode) -> Result<P2pStack, PulseError> {
    match mode {
        P2pMode::Memory { chain_id, peers } => {
            let (handle, inbound_rx) = MemoryP2pHandle::new(chain_id, peers);
            Ok(P2pStack {
                handle: Arc::new(handle),
                inbound_rx: Some(inbound_rx),
            })
        }
        P2pMode::Libp2p(cfg) => {
            let (handle, inbound_rx) = Libp2pHandle::new(cfg)?;
            Ok(P2pStack {
                handle: Arc::new(handle),
                inbound_rx: Some(inbound_rx),
            })
        }
    }
}

#[cfg(test)]
mod tests {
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
}

#[cfg(test)]
mod inventory_tests {
    #![allow(clippy::field_reassign_with_default)]

    use super::*;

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

    fn sample_block(hash: &str) -> Block {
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
                height: 1,
            },
            transactions: vec![],
        }
    }

    #[test]
    fn block_inventory_messages_roundtrip() {
        let msg = NetworkMessage::InvBlock {
            chain_id: "testnet".into(),
            hashes: vec!["h1".into(), "h2".into()],
        };
        let bytes = serde_json::to_vec(&msg).expect("serialize inventory message");
        let decoded: NetworkMessage =
            serde_json::from_slice(&bytes).expect("deserialize inventory message");
        match decoded {
            NetworkMessage::InvBlock { chain_id, hashes } => {
                assert_eq!(chain_id, "testnet");
                assert_eq!(hashes, vec!["h1".to_string(), "h2".to_string()]);
            }
            _ => panic!("unexpected variant"),
        }
    }

    #[test]
    fn addressed_getheaders_is_delivered_only_to_target_peer() {
        let inner = Arc::new(Mutex::new(InnerState {
            peer_id: "target-peer".into(),
            ..InnerState::default()
        }));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let request = NetworkMessage::GetHeaders {
            chain_id: "testnet".into(),
            locator: vec!["common".into()],
            stop_hash: None,
            limit: 128,
            request_id: Some("selected-segment-7".into()),
            requested_peer_id: Some("target-peer".into()),
        };
        let wire = serde_json::to_vec(&request).expect("serialize addressed GetHeaders");
        dispatch_network_message(
            "testnet",
            &wire,
            Some("requesting-peer"),
            &inner,
            &inbound_tx,
        );
        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::GetHeaders {
                peer_id: Some(peer),
                request_id: Some(request_id),
                locator,
                ..
            }) if peer == "requesting-peer"
                && request_id == "selected-segment-7"
                && locator == vec!["common".to_string()]
        ));

        let wrong_target = NetworkMessage::GetHeaders {
            chain_id: "testnet".into(),
            locator: vec!["common".into()],
            stop_hash: None,
            limit: 128,
            request_id: Some("selected-segment-7".into()),
            requested_peer_id: Some("other-peer".into()),
        };
        let wire = serde_json::to_vec(&wrong_target).expect("serialize wrong-target GetHeaders");
        dispatch_network_message(
            "testnet",
            &wire,
            Some("requesting-peer"),
            &inner,
            &inbound_tx,
        );
        assert!(inbound_rx.try_recv().is_err());
    }

    #[test]
    fn addressed_headers_preserve_owner_and_request_id() {
        let inner = Arc::new(Mutex::new(InnerState {
            peer_id: "requesting-peer".into(),
            ..InnerState::default()
        }));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let block = sample_block("unused-hash");
        let hash = protocol_block_hash(&block.header, "testnet").expect("header hash");
        let response = NetworkMessage::Headers {
            chain_id: "testnet".into(),
            headers: vec![HeaderInventory {
                hash: hash.clone(),
                header: block.header.clone(),
            }],
            request_id: Some("selected-segment-9".into()),
            requested_peer_id: Some("requesting-peer".into()),
        };
        let wire = serde_json::to_vec(&response).expect("serialize addressed Headers");
        dispatch_network_message("testnet", &wire, Some("selected-peer"), &inner, &inbound_tx);
        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Headers {
                peer_id: Some(peer),
                request_id: Some(request_id),
                headers,
            }) if peer == "selected-peer"
                && request_id == "selected-segment-9"
                && headers.len() == 1
                && headers[0].hash == hash
        ));

        let wrong_target = NetworkMessage::Headers {
            chain_id: "testnet".into(),
            headers: vec![HeaderInventory {
                hash: hash.clone(),
                header: block.header.clone(),
            }],
            request_id: Some("selected-segment-9".into()),
            requested_peer_id: Some("other-peer".into()),
        };
        let wire = serde_json::to_vec(&wrong_target).expect("serialize wrong-target Headers");
        dispatch_network_message("testnet", &wire, Some("selected-peer"), &inner, &inbound_tx);
        assert!(inbound_rx.try_recv().is_err());
    }

    #[test]
    fn get_block_message_roundtrip() {
        let msg = NetworkMessage::GetBlock {
            chain_id: "testnet".into(),
            hash: "h-request".into(),
            request_id: None,
            requesting_peer_id: None,
            requested_peer_id: None,
            request_kind: Some("generic".into()),
        };
        let bytes = serde_json::to_vec(&msg).expect("serialize get_block message");
        let decoded: NetworkMessage =
            serde_json::from_slice(&bytes).expect("deserialize get_block message");
        match decoded {
            NetworkMessage::GetBlock {
                chain_id,
                hash,
                request_id: _,
                requesting_peer_id: _,
                requested_peer_id: _,
                request_kind: _,
            } => {
                assert_eq!(chain_id, "testnet");
                assert_eq!(hash, "h-request");
            }
            _ => panic!("unexpected variant"),
        }
    }

    #[test]
    fn same_block_from_two_peers_is_accepted_once() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let block = sample_block("dedupe-block");
        let wire = serde_json::to_vec(&NetworkMessage::NewBlock {
            chain_id: "testnet".into(),
            block: block.clone(),
        })
        .expect("serialize block");

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        dispatch_network_message("testnet", &wire, Some("peer-b"), &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block {
                peer_id: Some(peer),
                block: received,
            }) if peer == "peer-a" && received.hash == block.hash
        ));
        assert!(inbound_rx.try_recv().is_err());
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_duplicates_suppressed, 1);
        let entry = guard.inbound_seen_cache.get("block:dedupe-block").unwrap();
        assert_eq!(entry.block_hash.as_deref(), Some("dedupe-block"));
        assert_eq!(entry.peer_source.as_deref(), Some("peer-a"));
    }

    #[test]
    fn block_refused_by_a_full_inbound_queue_is_not_recorded_as_seen() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        inner.lock().unwrap().inbound_queue_account = Some(Arc::clone(inbound_tx.account()));
        for i in 0..MAX_INBOUND_QUEUED_EVENTS {
            inbound_tx
                .send(InboundEvent::BlockAnnouncement {
                    hash: format!("filler-{i}"),
                })
                .unwrap();
        }
        let block = sample_block("queue-full-block");
        let wire = serde_json::to_vec(&NetworkMessage::NewBlock {
            chain_id: "testnet".into(),
            block: block.clone(),
        })
        .unwrap();

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        {
            let guard = inner.lock().unwrap();
            assert_eq!(
                guard.last_drop_reason.as_deref(),
                Some("inbound_queue_full")
            );
            assert!(!guard
                .inbound_seen_cache
                .contains_key("block:queue-full-block"));
            assert_eq!(guard.inbound_unique_block_window_count, 0);
            assert_eq!(inbound_tx.account().status().shed_events_total, 1);
        }

        // Once the node drains the queue, a later copy is delivered.
        while inbound_rx.try_recv().is_ok() {}
        dispatch_network_message("testnet", &wire, Some("peer-b"), &inner, &inbound_tx);
        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block { block: received, .. }) if received.hash == block.hash
        ));
        let status = inbound_tx.account().status();
        assert_eq!((status.queued_events, status.queued_weight), (0, 0));
    }

    #[test]
    fn oversized_non_block_message_is_refused_before_decoding_and_scored() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        // Not valid JSON past the tag: it would fail to decode, so a
        // decode-failure count of 0 shows the bytes were never decoded.
        let mut wire = br#"{"type":"GetTips""#.to_vec();
        wire.resize(MAX_NON_BLOCK_MESSAGE_BYTES + 1, b'x');

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);

        assert!(inbound_rx.try_recv().is_err());
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_oversized_rejected_total, 1);
        assert_eq!(guard.inbound_decode_failed, 0);
        assert_eq!(
            guard.last_drop_reason.as_deref(),
            Some("oversized_for_message_kind")
        );
        assert!(guard.peer_book.contains_key("peer-a"));
    }

    /// Pin the budget window so a wall-clock second boundary during the test
    /// cannot reset it: `now - u64::MAX` saturates to 0.
    fn pin_unique_block_window(inner: &Arc<Mutex<InnerState>>, used: usize) {
        let mut guard = inner.lock().unwrap();
        guard.inbound_unique_block_window_started_unix = u64::MAX;
        guard.inbound_unique_block_window_count = used;
    }

    fn new_block_wire(block: &Block) -> Vec<u8> {
        serde_json::to_vec(&NetworkMessage::NewBlock {
            chain_id: "testnet".into(),
            block: block.clone(),
        })
        .expect("serialize block")
    }

    fn relay_verdict_for(
        inner: &Arc<Mutex<InnerState>>,
        inbound_tx: &InboundSender,
        wire: &[u8],
        peer: &str,
    ) -> gossipsub::MessageAcceptance {
        let marks = GossipDispatchMarks::take(inner);
        dispatch_network_message("testnet", wire, Some(peer), inner, inbound_tx);
        marks.relay_verdict(inner)
    }

    fn accepted(verdict: gossipsub::MessageAcceptance) -> bool {
        matches!(verdict, gossipsub::MessageAcceptance::Accept)
    }

    fn get_block_wire(hash: &str, request_id: Option<&str>, to: Option<&str>) -> Vec<u8> {
        serde_json::to_vec(&NetworkMessage::GetBlock {
            chain_id: "testnet".into(),
            hash: hash.into(),
            request_id: request_id.map(str::to_string),
            requesting_peer_id: None,
            requested_peer_id: to.map(str::to_string),
            request_kind: Some("generic".into()),
        })
        .expect("serialize get block")
    }

    /// A block whose hash and transaction bodies are bound to its content.
    fn bound_block(tag: u64, transactions: Vec<Transaction>) -> Block {
        let header = pulsedag_core::types::BlockHeader {
            version: 1,
            parents: vec!["11".repeat(32)],
            timestamp: 1_700_000_000 + tag,
            difficulty: 1,
            nonce: tag,
            merkle_root: compute_merkle_root(&transactions),
            state_root: "22".repeat(32),
            blue_score: 1,
            height: 1,
        };
        Block {
            hash: protocol_block_hash(&header, "testnet").expect("protocol hash"),
            header,
            transactions,
        }
    }

    fn bound_tx(fee: u64) -> Transaction {
        let mut tx = sample_tx("");
        tx.fee = fee;
        tx.txid = compute_txid(&tx);
        tx
    }

    fn block_data_wire(block: &Block, request_id: Option<&str>) -> Vec<u8> {
        serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(block.clone()),
            request_id: request_id.map(str::to_string),
            request_hash: Some(block.hash.clone()),
        })
        .expect("serialize block data")
    }

    #[test]
    fn gossipsub_holds_messages_until_dispatch_reports_them() {
        assert!(pulsedag_gossipsub_config().validate_messages());
    }

    #[test]
    fn gossip_relay_forwards_kept_blocks_and_withholds_shed_ones() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        pin_unique_block_window(&inner, 0);
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        inner.lock().unwrap().last_drop_reason = Some("older".into());

        let kept = new_block_wire(&sample_block("relay-kept"));
        assert!(accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &kept,
            "peer-a"
        )));
        assert!(inbound_rx.try_recv().is_ok());
        // Telemetry keeps the last real drop reason across a kept message.
        assert_eq!(
            inner.lock().unwrap().last_drop_reason.as_deref(),
            Some("older")
        );

        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        let shed = new_block_wire(&sample_block("relay-shed"));
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &shed,
            "peer-a"
        )));
        assert!(inbound_rx.try_recv().is_err());
        assert_eq!(
            inner.lock().unwrap().last_drop_reason.as_deref(),
            Some("inbound_unique_block_budget_exhausted")
        );
        // Undecodable input is dropped and never forwarded either.
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            b"not json",
            "peer-a"
        )));
        assert_eq!(inner.lock().unwrap().gossip_relay_withheld_total, 2);
    }

    fn plain_tx(txid: &str) -> Transaction {
        Transaction {
            txid: txid.into(),
            version: 1,
            inputs: vec![],
            outputs: vec![],
            fee: 10,
            nonce: 1,
        }
    }

    fn new_tx_wire(txid: &str) -> Vec<u8> {
        serde_json::to_vec(&NetworkMessage::NewTransaction {
            chain_id: "testnet".into(),
            transaction: plain_tx(txid),
        })
        .expect("serialize tx")
    }

    #[test]
    fn a_drop_recorded_by_another_task_does_not_withhold_a_kept_message() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        pin_unique_block_window(&inner, 0);
        let (inbound_tx, _inbound_rx) = crate::inbound_channel();
        let marks = GossipDispatchMarks::take(&inner);
        dispatch_network_message(
            "testnet",
            &new_block_wire(&sample_block("kept-while-broadcasting")),
            Some("peer-a"),
            &inner,
            &inbound_tx,
        );
        // An outbound broadcast on another thread records its own drop while
        // this message is between dispatch and verdict (Codex review).
        let other = Arc::clone(&inner);
        std::thread::spawn(move || {
            note_drop_reason(
                &mut other.lock().unwrap(),
                "duplicate_block_outbound".into(),
            );
        })
        .join()
        .unwrap();
        assert!(accepted(marks.relay_verdict(&inner)));
    }

    #[test]
    fn a_message_refused_at_a_full_inbound_queue_is_not_forwarded() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, _inbound_rx) = crate::inbound_channel();
        let kept = new_tx_wire("tx-kept");
        assert!(accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &kept,
            "peer-a"
        )));
        let mut filled = 0;
        while inbound_tx
            .send(InboundEvent::Transaction(plain_tx(&format!(
                "fill-{filled}"
            ))))
            .is_ok()
        {
            filled += 1;
            assert!(filled < 1_000_000, "inbound queue never filled");
        }
        let shed = new_tx_wire("tx-shed");
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &shed,
            "peer-a"
        )));
    }

    #[test]
    fn a_dropped_answer_to_a_transit_request_is_forwarded_once() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        inner.lock().unwrap().peer_id = "victim".into();
        let (inbound_tx, _inbound_rx) = crate::inbound_channel();

        // n1 asks the holder for P; the request crosses this node.
        let parent = bound_block(1, vec![bound_tx(3)]);
        let request = get_block_wire(&parent.hash, Some("req-1"), Some("holder"));
        assert!(accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &request,
            "n1"
        )));

        // Saturated: this node sheds blocks, and the answer is not its own.
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        // A forged body with genuine transaction IDs passes the shape check
        // but must not use up the single answer.
        let mut forged = parent.clone();
        forged.transactions[0].fee += 1;
        let forged = block_data_wire(&forged, Some("req-1"));
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &forged,
            "holder"
        )));
        // Another genuine block for the same request ID cannot use it either.
        let other = block_data_wire(&bound_block(2, vec![]), Some("req-1"));
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &other,
            "holder"
        )));
        // Nor can answers the requester would reject: from another responder,
        // or without the requested hash in the envelope.
        let wrong_responder = block_data_wire(&parent, Some("req-1"));
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &wrong_responder,
            "intruder"
        )));
        let no_request_hash = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(parent.clone()),
            request_id: Some("req-1".into()),
            request_hash: None,
        })
        .expect("serialize block data");
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &no_request_hash,
            "holder"
        )));

        let answer = block_data_wire(&parent, Some("req-1"));
        assert!(accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &answer,
            "holder"
        )));
        assert_eq!(
            inner.lock().unwrap().last_drop_reason.as_deref(),
            Some("uncorrelated_block_data_response")
        );
        // One answer per request: a later copy is withheld.
        let copy = block_data_wire(&parent, Some("req-1"));
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &copy,
            "peer-b"
        )));
        // An answer to a request nobody sent through here is withheld.
        let stray = block_data_wire(&bound_block(3, vec![]), Some("never-seen"));
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &stray,
            "holder"
        )));
        let guard = inner.lock().unwrap();
        assert_eq!(guard.gossip_relay_transit_answers_forwarded_total, 1);
        assert_eq!(guard.gossip_relay_withheld_total, 6);
    }

    #[test]
    fn an_answer_for_a_block_this_node_already_has_is_forwarded_once() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        inner.lock().unwrap().peer_id = "relay".into();
        pin_unique_block_window(&inner, 0);
        let (inbound_tx, _inbound_rx) = crate::inbound_channel();

        let wanted = bound_block(6, vec![bound_tx(7)]);
        let announced = new_block_wire(&wanted);
        assert!(accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &announced,
            "peer-a"
        )));
        let request = get_block_wire(&wanted.hash, None, None);
        assert!(accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &request,
            "n1"
        )));

        let answer = block_data_wire(&wanted, None);
        assert!(accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &answer,
            "holder"
        )));
        assert_eq!(
            inner.lock().unwrap().last_drop_reason.as_deref(),
            Some("duplicate_block_data")
        );
        let copy = block_data_wire(&wanted, None);
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &copy,
            "peer-b"
        )));
    }

    #[test]
    fn a_shed_answer_to_a_broadcast_request_is_forwarded_once() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        inner.lock().unwrap().peer_id = "victim".into();
        let (inbound_tx, _inbound_rx) = crate::inbound_channel();

        let wanted = bound_block(4, vec![bound_tx(5)]);
        let request = get_block_wire(&wanted.hash, None, None);
        assert!(accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &request,
            "n1"
        )));

        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        let mut forged = wanted.clone();
        forged.transactions[0].fee += 1;
        let forged = block_data_wire(&forged, None);
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &forged,
            "peer-x"
        )));

        let answer = block_data_wire(&wanted, None);
        assert!(accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &answer,
            "holder"
        )));
        assert_eq!(
            inner.lock().unwrap().last_drop_reason.as_deref(),
            Some("inbound_unique_block_budget_exhausted")
        );
        // A later copy, and unrequested generic BlockData, are withheld.
        let copy = block_data_wire(&wanted, None);
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &copy,
            "peer-b"
        )));
        let unrequested = block_data_wire(&bound_block(5, vec![]), None);
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &unrequested,
            "peer-b"
        )));
    }

    #[test]
    fn a_request_addressed_to_this_node_opens_no_transit_answer() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        inner.lock().unwrap().peer_id = "victim".into();
        let (inbound_tx, _inbound_rx) = crate::inbound_channel();
        let mine = bound_block(6, vec![]);
        let request = get_block_wire(&mine.hash, Some("req-mine"), Some("victim"));
        assert!(accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &request,
            "n1"
        )));
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        let answer = block_data_wire(&mine, Some("req-mine"));
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &answer,
            "holder"
        )));
    }

    #[test]
    fn unique_block_budget_caps_trivial_difficulty_flood_across_peers() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        pin_unique_block_window(&inner, 0);
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let extra = 5;
        for i in 0..INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW + extra {
            // Distinct blocks declaring a trivial difficulty: P2P cannot tell
            // them from valid ones, which is the flood the budget exists for.
            let block = sample_block(&format!("flood-{i}"));
            let peer = format!("sybil-{}", i % 16);
            dispatch_network_message(
                "testnet",
                &new_block_wire(&block),
                Some(peer.as_str()),
                &inner,
                &inbound_tx,
            );
        }

        let mut delivered = 0;
        while let Ok(event) = inbound_rx.try_recv() {
            assert!(matches!(event, InboundEvent::Block { .. }));
            delivered += 1;
        }
        assert_eq!(delivered, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_unique_block_budget_shed_total, extra as u64);
        assert_eq!(
            guard.last_drop_reason.as_deref(),
            Some("inbound_unique_block_budget_exhausted")
        );
        let shed_id = format!("block:flood-{INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW}");
        assert!(
            !guard.inbound_seen_cache.contains_key(&shed_id),
            "a shed block must stay unseen so it can be delivered later"
        );
    }

    /// Regression: an earlier revision of this change prechecked PoW in P2P
    /// with the legacy v1 adapter. Activated v2 uses a different adapter
    /// (chain id in the preimage), so valid v2 blocks were dropped before
    /// reaching core. P2P must not judge work at all.
    #[test]
    fn valid_activated_v2_block_is_queued_when_legacy_pow_would_reject_it() {
        let chain_id = "pulsedag-private-v2.4.0";
        let mut header = sample_block("unused").header;
        header.version = BLOCK_HEADER_VERSION_V2;
        header.parents = vec!["11".repeat(32)];
        header.difficulty = 8;
        let v2_meets = |header: &pulsedag_core::types::BlockHeader| {
            pulsedag_core::canonical_pow_v2_adapter()
                .evaluate_header(header, chain_id)
                .expect("v2 pow evaluation")
                .comparison
                == pulsedag_core::PowTargetComparison::MeetsTarget
        };
        header.nonce = (0..20_000u64)
            .find(|nonce| {
                header.nonce = *nonce;
                v2_meets(&header) && !pulsedag_core::pow_validation_result(&header).accepted
            })
            .expect("a nonce valid under v2 PoW and rejected by legacy v1 PoW");
        let block = Block {
            hash: compute_block_hash_v2(&header, chain_id).expect("v2 block hash"),
            header,
            transactions: vec![],
        };
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let wire = serde_json::to_vec(&NetworkMessage::NewBlock {
            chain_id: chain_id.into(),
            block: block.clone(),
        })
        .expect("serialize v2 block");

        dispatch_network_message(chain_id, &wire, Some("peer-a"), &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block { block: received, .. }) if received.hash == block.hash
        ));
        assert_eq!(inner.lock().unwrap().invalid_blocks_received, 0);
    }

    #[test]
    fn gossipsub_requires_signed_authored_messages() {
        assert!(matches!(
            pulsedag_gossipsub_config().validation_mode(),
            ValidationMode::Strict
        ));
    }

    #[test]
    fn gossipsub_message_limit_holds_any_consensus_valid_block() {
        let config = pulsedag_gossipsub_config();
        assert_eq!(config.max_transmit_size(), MAX_GOSSIP_MESSAGE_BYTES);
    }

    #[test]
    fn unique_block_budget_does_not_spend_on_duplicates() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        pin_unique_block_window(&inner, 0);
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let block = sample_block("budget-dup");
        let wire = new_block_wire(&block);

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        dispatch_network_message("testnet", &wire, Some("peer-b"), &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block { .. })
        ));
        assert!(inbound_rx.try_recv().is_err());
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_duplicates_suppressed, 1);
        assert_eq!(guard.inbound_unique_block_budget_shed_total, 0);
    }

    #[test]
    fn shed_block_is_delivered_after_window_reset() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let wire = new_block_wire(&sample_block("budget-retry"));

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        assert!(inbound_rx.try_recv().is_err());

        // A window that started at the epoch has expired: the next admission
        // resets it.
        inner
            .lock()
            .unwrap()
            .inbound_unique_block_window_started_unix = 0;
        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block { .. })
        ));
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_unique_block_budget_shed_total, 1);
        assert_eq!(guard.inbound_unique_block_window_count, 1);
        assert_eq!(guard.inbound_duplicates_suppressed, 0);
    }

    #[test]
    fn correlated_response_refused_by_a_full_queue_leaves_its_request_open() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        inner.lock().unwrap().outstanding_getblock_requests.insert(
            "req-full".into(),
            OutstandingGetBlockRequest {
                request_id: "req-full".into(),
                target_peer_id: "peer-a".into(),
                block_hash: "full-queue-block".into(),
                completed: false,
            },
        );
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        inner.lock().unwrap().inbound_queue_account = Some(Arc::clone(inbound_tx.account()));
        for i in 0..MAX_INBOUND_QUEUED_EVENTS {
            inbound_tx
                .send(InboundEvent::BlockAnnouncement {
                    hash: format!("filler-{i}"),
                })
                .unwrap();
        }
        let wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(sample_block("full-queue-block")),
            request_id: Some("req-full".into()),
            request_hash: Some("full-queue-block".into()),
        })
        .expect("serialize block data");

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        assert!(!inner.lock().unwrap().outstanding_getblock_requests["req-full"].completed);

        while inbound_rx.try_recv().is_ok() {}
        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block { .. })
        ));
        let guard = inner.lock().unwrap();
        assert!(guard.outstanding_getblock_requests["req-full"].completed);
        assert_eq!(guard.getblock_responses_correlated_total, 1);
        assert_eq!(guard.duplicate_correlated_response_total, 0);
    }

    #[test]
    fn inventory_refused_by_a_full_queue_stays_requestable() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        inner.lock().unwrap().inbound_queue_account = Some(Arc::clone(inbound_tx.account()));
        for i in 0..MAX_INBOUND_QUEUED_EVENTS {
            inbound_tx
                .send(InboundEvent::BlockAnnouncement {
                    hash: format!("filler-{i}"),
                })
                .unwrap();
        }
        let hash = "ab".repeat(32);
        let wire = serde_json::to_vec(&NetworkMessage::InvBlock {
            chain_id: "testnet".into(),
            hashes: vec![hash.clone()],
        })
        .expect("serialize inv");

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        {
            let guard = inner.lock().unwrap();
            assert!(!guard.known_block_hashes.contains(&hash));
            assert_eq!(guard.inv_hashes_requested, 0);
        }

        while inbound_rx.try_recv().is_ok() {}
        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        match inbound_rx.try_recv() {
            Ok(InboundEvent::BlockInventory { hashes }) => assert_eq!(hashes, vec![hash.clone()]),
            other => panic!("expected the inventory once the queue drained, got {other:?}"),
        }
        let guard = inner.lock().unwrap();
        assert!(guard.known_block_hashes.contains(&hash));
        assert_eq!(guard.inv_hashes_requested, 1);
    }

    #[test]
    fn correlated_recovery_response_is_delivered_under_saturation_once() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        inner.lock().unwrap().outstanding_getblock_requests.insert(
            "req-recover".into(),
            OutstandingGetBlockRequest {
                request_id: "req-recover".into(),
                target_peer_id: "peer-a".into(),
                block_hash: "recover-block".into(),
                completed: false,
            },
        );
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(sample_block("recover-block")),
            request_id: Some("req-recover".into()),
            request_hash: Some("recover-block".into()),
        })
        .expect("serialize block data");

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block { .. })
        ));

        // Replaying the same response must not complete the request twice.
        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        assert!(inbound_rx.try_recv().is_err());

        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_unique_block_budget_shed_total, 0);
        assert_eq!(guard.getblock_responses_correlated_total, 1);
        assert_eq!(guard.duplicate_correlated_response_total, 1);
        assert!(guard.outstanding_getblock_requests["req-recover"].completed);
    }

    fn insert_outstanding_request(inner: &Arc<Mutex<InnerState>>, request_id: &str, hash: &str) {
        inner.lock().unwrap().outstanding_getblock_requests.insert(
            request_id.into(),
            OutstandingGetBlockRequest {
                request_id: request_id.into(),
                target_peer_id: "peer-a".into(),
                block_hash: hash.into(),
                completed: false,
            },
        );
    }

    fn correlated_block_data_wire(block: &Block, request_id: &str) -> Vec<u8> {
        serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(block.clone()),
            request_id: Some(request_id.into()),
            request_hash: Some(block.hash.clone()),
        })
        .expect("serialize block data")
    }

    /// Production dispatch runs on one runtime task, but the seen check and
    /// the completion commit take separate lock acquisitions, so this pins
    /// the outcome under real interleaving. A race needs two threads inside
    /// the window at once, so the test repeats many rounds from a barrier.
    #[test]
    fn concurrent_duplicate_arrivals_are_delivered_once() {
        const THREADS: usize = 16;
        let gossip = new_block_wire(&sample_block("race-gossip"));
        let response = correlated_block_data_wire(&sample_block("race-response"), "req-race");
        for round in 0..64 {
            let inner = Arc::new(Mutex::new(InnerState::default()));
            pin_unique_block_window(&inner, 0);
            insert_outstanding_request(&inner, "req-race", "race-response");
            let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
            let barrier = std::sync::Barrier::new(THREADS);

            std::thread::scope(|scope| {
                for i in 0..THREADS {
                    let (inner, inbound_tx, barrier) = (&inner, &inbound_tx, &barrier);
                    let wire = if i % 2 == 0 { &gossip } else { &response };
                    scope.spawn(move || {
                        barrier.wait();
                        dispatch_network_message(
                            "testnet",
                            wire,
                            Some("peer-a"),
                            inner,
                            inbound_tx,
                        );
                    });
                }
            });

            let mut hashes = Vec::new();
            while let Ok(InboundEvent::Block { block, .. }) = inbound_rx.try_recv() {
                hashes.push(block.hash);
            }
            hashes.sort();
            assert_eq!(
                hashes,
                vec!["race-gossip", "race-response"],
                "round {round}"
            );
            let guard = inner.lock().unwrap();
            assert_eq!(
                guard.getblock_responses_correlated_total, 1,
                "round {round}"
            );
            assert_eq!(
                guard.duplicate_correlated_response_total,
                (THREADS / 2 - 1) as u64,
                "round {round}"
            );
        }
    }

    fn generic_block_data_wire(block: &Block) -> Vec<u8> {
        serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(block.clone()),
            request_id: None,
            request_hash: Some(block.hash.clone()),
        })
        .expect("serialize generic block data")
    }

    /// A v1 block whose hash and merkle root are canonical digests of its own
    /// content, so validate_inbound_block_shape binds both, unlike the
    /// sample_block identifiers.
    fn canonical_block(nonce: u64) -> Block {
        let mut header = sample_block("unused").header;
        header.version = BLOCK_HEADER_VERSION_V1;
        header.parents = vec!["22".repeat(32)];
        header.nonce = nonce;
        header.merkle_root = compute_merkle_root(&[]);
        Block {
            hash: compute_block_hash(&header),
            header,
            transactions: vec![],
        }
    }

    fn test_handle(
        inner: &Arc<Mutex<InnerState>>,
    ) -> (Libp2pHandle, mpsc::UnboundedReceiver<OutboundMessage>) {
        let (outbound_tx, outbound_rx) = mpsc::unbounded_channel::<OutboundMessage>();
        (
            Libp2pHandle {
                inner: inner.clone(),
                outbound_tx,
            },
            outbound_rx,
        )
    }

    fn dispatch_generic(inner: &Arc<Mutex<InnerState>>, block: &Block) -> Option<Block> {
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        dispatch_network_message(
            "testnet",
            &generic_block_data_wire(block),
            Some("peer-a"),
            inner,
            &inbound_tx,
        );
        match inbound_rx.try_recv() {
            Ok(InboundEvent::Block { block, .. }) => Some(block),
            _ => None,
        }
    }

    #[test]
    fn claim_only_generic_requests_never_register_or_refresh() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, mut outbound_rx) = test_handle(&inner);
        let announced = canonical_block(30);
        let needed = canonical_block(31);

        // A request justified only by a peer's claim is sent but not
        // registered, so its answer stays budgeted.
        handle.request_block(&announced.hash).expect("send");
        assert!(matches!(
            outbound_rx.try_recv(),
            Ok(OutboundMessage::GetBlock(hash)) if hash == announced.hash
        ));
        assert!(!inner
            .lock()
            .unwrap()
            .generic_getblock_registrations
            .contains_key(&announced.hash));
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        assert!(dispatch_generic(&inner, &announced).is_none());

        // An unregistered retry of a dependency request inherits its
        // registration without refreshing it.
        handle
            .request_block_for_dependency(&needed.hash)
            .expect("send");
        let registered_at = requested_at(&inner, &needed.hash).expect("registered");
        inner
            .lock()
            .unwrap()
            .generic_getblock_registrations
            .insert(needed.hash.clone(), registration_at(registered_at - 30));
        handle.request_block(&needed.hash).expect("retry");
        assert_eq!(requested_at(&inner, &needed.hash), Some(registered_at - 30));
        assert!(dispatch_generic(&inner, &needed).is_some());
    }

    #[test]
    fn released_generic_request_no_longer_bypasses_budget() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, _outbound_rx) = test_handle(&inner);
        let block = canonical_block(32);
        let id = handle
            .request_block_for_dependency(&block.hash)
            .expect("send")
            .expect("registered");
        // A wrong id, a repeated release or an unknown hash is a no-op.
        handle
            .release_generic_getblock(&block.hash, id + 1)
            .expect("release");
        assert!(requested_at(&inner, &block.hash).is_some());
        handle
            .release_generic_getblock(&block.hash, id)
            .expect("release");
        handle
            .release_generic_getblock(&block.hash, id)
            .expect("release");
        handle
            .release_generic_getblock(&canonical_hash(999), id)
            .expect("release");
        {
            let guard = inner.lock().unwrap();
            assert!(guard.generic_getblock_registrations.is_empty());
            assert_eq!(guard.generic_getblock_released_total, 1);
        }
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        assert!(dispatch_generic(&inner, &block).is_none());
    }

    #[test]
    fn ended_dependency_release_follows_registration_ownership() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, _outbound_rx) = test_handle(&inner);
        let block = canonical_block(34);

        // dependency -> terminal -> claim-only reopen: the reopen does not
        // own a registration, so releasing the ended one removes it and the
        // claim-only answer stays budgeted.
        let ended = handle
            .request_block_for_dependency(&block.hash)
            .expect("send")
            .expect("registered");
        handle
            .request_block(&block.hash)
            .expect("claim-only reopen");
        handle
            .release_generic_getblock(&block.hash, ended)
            .expect("release");
        assert!(requested_at(&inner, &block.hash).is_none());
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        assert!(dispatch_generic(&inner, &block).is_none());

        // dependency -> terminal -> new dependency: the stale release keeps
        // the new registration, whose own release then removes it.
        let ended = handle
            .request_block_for_dependency(&block.hash)
            .expect("send")
            .expect("registered");
        let reopened = handle
            .request_block_for_dependency(&block.hash)
            .expect("send")
            .expect("registered");
        assert_ne!(ended, reopened);
        handle
            .release_generic_getblock(&block.hash, ended)
            .expect("stale release");
        assert_eq!(
            registration_of(&inner, &block.hash).map(|r| r.id),
            Some(reopened)
        );
        assert!(
            dispatch_generic(&inner, &block).is_some(),
            "reopened request keeps the exemption"
        );

        // A failed new dependency send restores the ended registration, and
        // the ended release still removes it.
        let other = canonical_block(35);
        let ended = handle
            .request_block_for_dependency(&other.hash)
            .expect("send")
            .expect("registered");
        let closed = closed_handle(&inner);
        assert!(closed.request_block_for_dependency(&other.hash).is_err());
        assert_eq!(
            registration_of(&inner, &other.hash).map(|r| r.id),
            Some(ended)
        );
        handle
            .release_generic_getblock(&other.hash, ended)
            .expect("release");
        assert!(requested_at(&inner, &other.hash).is_none());
    }

    fn telemetry(handle: &Libp2pHandle) -> (u64, u64, u64, u64, u64) {
        let status = handle.status().expect("status");
        (
            status.generic_getblock_registrations_committed_total,
            status.generic_getblock_registrations_consumed_total,
            status.generic_getblock_exempt_saturated_deliveries_total,
            status.generic_getblock_released_total,
            status.generic_getblock_registrations_held,
        )
    }

    #[test]
    fn generic_getblock_registration_telemetry_tracks_lifecycle() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, _outbound_rx) = test_handle(&inner);
        assert_eq!(telemetry(&handle), (0, 0, 0, 0, 0));

        let answered = canonical_block(40);
        let released = canonical_block(41);
        handle
            .request_block(&canonical_hash(42))
            .expect("claim-only");
        handle
            .request_block_for_dependency(&answered.hash)
            .expect("send");
        let id = handle
            .request_block_for_dependency(&released.hash)
            .expect("send")
            .expect("registered");
        // Claim-only requests are not registrations.
        assert_eq!(telemetry(&handle), (2, 0, 0, 0, 2));

        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        assert!(dispatch_generic(&inner, &answered).is_some());
        assert_eq!(telemetry(&handle), (2, 1, 1, 0, 1));

        handle
            .release_generic_getblock(&released.hash, id)
            .expect("release");
        assert_eq!(telemetry(&handle), (2, 1, 1, 1, 0));
    }

    #[test]
    fn committed_registrations_exclude_failed_sends() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, _outbound_rx) = test_handle(&inner);
        let refreshed = canonical_block(43);
        handle
            .request_block_for_dependency(&refreshed.hash)
            .expect("send");
        let closed = closed_handle(&inner);
        // Failed refresh of a held registration, and failed new registration.
        assert!(closed
            .request_block_for_dependency(&refreshed.hash)
            .is_err());
        assert!(closed
            .request_block_for_dependency(&canonical_block(44).hash)
            .is_err());
        let (committed, _, _, _, held) = telemetry(&handle);
        assert_eq!((committed, held), (1, 1));
        // The id allocator still moved: ids stay monotonic across failures.
        assert!(inner.lock().unwrap().generic_getblock_next_registration_id >= 3);
    }

    #[test]
    fn saturated_exempt_delivery_counts_only_delivered_nonduplicate_answers_under_exhaustion() {
        // Unsaturated: consumed, delivered, but the budget alone would have
        // admitted it, so it is not a saturated exempt delivery.
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, _outbound_rx) = test_handle(&inner);
        let block = canonical_block(45);
        handle
            .request_block_for_dependency(&block.hash)
            .expect("send");
        pin_unique_block_window(&inner, 0);
        assert!(dispatch_generic(&inner, &block).is_some());
        assert_eq!(telemetry(&handle).1, 1);
        assert_eq!(telemetry(&handle).2, 0);

        // Saturated and delivered: counted once.
        let block = canonical_block(46);
        handle
            .request_block_for_dependency(&block.hash)
            .expect("send");
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        let used_before = inner.lock().unwrap().inbound_unique_block_window_count;
        assert!(dispatch_generic(&inner, &block).is_some());
        assert_eq!(telemetry(&handle).2, 1);
        // Observing did not change the budget.
        assert_eq!(
            inner.lock().unwrap().inbound_unique_block_window_count,
            used_before
        );

        // Saturated duplicate: the registration is consumed, but the answer
        // is suppressed as a duplicate, so it is not a delivery.
        let block = canonical_block(47);
        assert!(
            dispatch_generic(&inner, &block).is_none(),
            "shed: not requested"
        );
        handle
            .request_block_for_dependency(&block.hash)
            .expect("send");
        {
            let mut guard = inner.lock().unwrap();
            let id = message_id_for_block(&block);
            assert!(mark_inbound_block_seen(
                &mut guard,
                id,
                block.hash.clone(),
                None,
                now_unix()
            ));
        }
        assert!(dispatch_generic(&inner, &block).is_none());
        assert_eq!(telemetry(&handle).1, 3);
        assert_eq!(telemetry(&handle).2, 1);

        // Saturated but the node's inbound channel is closed: not delivered.
        let block = canonical_block(48);
        handle
            .request_block_for_dependency(&block.hash)
            .expect("send");
        let (inbound_tx, inbound_rx) = crate::inbound_channel();
        drop(inbound_rx);
        dispatch_network_message(
            "testnet",
            &generic_block_data_wire(&block),
            Some("peer-a"),
            &inner,
            &inbound_tx,
        );
        assert_eq!(telemetry(&handle).1, 4);
        assert_eq!(telemetry(&handle).2, 1);
    }

    #[test]
    fn claim_only_request_flood_cannot_occupy_registration_capacity() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, _outbound_rx) = test_handle(&inner);
        for i in 0..(MAX_TRACKED_GENERIC_GETBLOCK_REQUESTS * 2) {
            handle.request_block(&canonical_hash(i)).expect("send");
            // The swarm would drain the outbound queue; model that so the
            // flood is limited by registration, not by queue backpressure.
            let mut guard = inner.lock().unwrap();
            guard.queued_messages = 0;
            guard.queued_block_messages = 0;
        }
        assert!(inner
            .lock()
            .unwrap()
            .generic_getblock_registrations
            .is_empty());
        let needed = canonical_block(33);
        handle
            .request_block_for_dependency(&needed.hash)
            .expect("send");
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        assert!(dispatch_generic(&inner, &needed).is_some());
    }

    #[test]
    fn requested_generic_getblock_response_bypasses_saturated_budget() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, _outbound_rx) = test_handle(&inner);
        let requested = canonical_block(1);
        handle
            .request_block_for_dependency(&requested.hash)
            .expect("broadcast getblock");
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);

        // The answer to our own broadcast request is admitted under saturation.
        let delivered = dispatch_generic(&inner, &requested).expect("requested answer admitted");
        assert_eq!(delivered.hash, requested.hash);

        // A canonical generic response for a hash we never requested is budgeted.
        assert!(dispatch_generic(&inner, &canonical_block(2)).is_none());

        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_unique_block_budget_shed_total, 1);
        assert!(
            !guard
                .generic_getblock_registrations
                .contains_key(&requested.hash),
            "one answer consumes the request"
        );
    }

    #[test]
    fn requested_generic_exemption_requires_content_bound_to_requested_hash() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, _outbound_rx) = test_handle(&inner);
        let requested = canonical_block(3);
        handle
            .request_block_for_dependency(&requested.hash)
            .expect("broadcast getblock");
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);

        // Requested hash, different header: the hash no longer matches content.
        let mut wrong_header = requested.clone();
        wrong_header.header.timestamp += 1;
        assert!(dispatch_generic(&inner, &wrong_header).is_none());

        // Requested hash, header intact, different body: merkle mismatch.
        let mut wrong_body = requested.clone();
        wrong_body.transactions = vec![Transaction {
            txid: "tx-not-in-merkle-root".into(),
            version: 1,
            inputs: vec![],
            outputs: vec![],
            fee: 10,
            nonce: 1,
        }];
        assert!(dispatch_generic(&inner, &wrong_body).is_none());

        {
            let guard = inner.lock().unwrap();
            assert_eq!(guard.invalid_blocks_received, 2);
            assert_eq!(
                guard.last_drop_reason.as_deref(),
                Some("invalid_block_data_merkle_root_mismatch")
            );
            assert!(
                guard
                    .generic_getblock_registrations
                    .contains_key(&requested.hash),
                "malformed answers must not consume the request"
            );
        }

        // The genuine block for the requested hash still gets through.
        assert!(dispatch_generic(&inner, &requested).is_some());
        assert_eq!(
            inner.lock().unwrap().inbound_unique_block_budget_shed_total,
            0
        );
    }

    fn txid_bound_transaction(version: u32, nonce: u64) -> Transaction {
        let mut tx = Transaction {
            txid: String::new(),
            version,
            inputs: vec![pulsedag_core::types::TxInput {
                previous_output: pulsedag_core::types::OutPoint {
                    txid: "ab".repeat(32),
                    index: 0,
                },
                public_key: "cd".repeat(32),
                signature: "ef".repeat(64),
            }],
            outputs: vec![pulsedag_core::types::TxOutput {
                address: "pulse1recipient".into(),
                amount: 1_000,
            }],
            fee: 10,
            nonce,
        };
        tx.txid = match version {
            TRANSACTION_VERSION_V1 => compute_txid(&tx),
            _ => compute_txid_v2(&tx, "testnet").expect("v2 txid"),
        };
        tx
    }

    /// `canonical_block` with transactions: hash, merkle root and every txid
    /// are bound to the block's content.
    fn canonical_block_with(nonce: u64, transactions: Vec<Transaction>) -> Block {
        let mut header = canonical_block(nonce).header;
        header.merkle_root = compute_merkle_root(&transactions);
        Block {
            hash: compute_block_hash(&header),
            header,
            transactions,
        }
    }

    #[test]
    fn consensus_coinbase_builders_produce_bound_transaction_identities() {
        // The exemption must accept the coinbase identities the existing
        // consensus builders derive, for both legacy transaction versions.
        let v1 = pulsedag_core::mining::build_coinbase_transaction("pulse1miner", 50, 7);
        let v2 = pulsedag_core::mining_v2::build_coinbase_transaction_v2(
            "pulse1miner",
            50,
            7,
            "testnet",
        )
        .expect("v2 coinbase");
        assert_eq!(v1.version, TRANSACTION_VERSION_V1);
        assert_eq!(v2.version, TRANSACTION_VERSION_V2);
        assert!(transaction_body_is_bound(&v1, "testnet"));
        assert!(transaction_body_is_bound(&v2, "testnet"));
        assert!(!transaction_body_is_bound(&v2, "other-chain"));

        let block = canonical_block_with(9, vec![v1, v2]);
        assert!(inbound_block_content_is_bound(&block, "testnet"));
        assert!(!inbound_block_content_is_bound(&block, "other-chain"));
    }

    #[test]
    fn generic_exemption_rejects_root_preserving_duplicate_transactions() {
        let txs = |n: u64| -> Vec<Transaction> {
            (0..n)
                .map(|i| txid_bound_transaction(TRANSACTION_VERSION_V1, 100 + i))
                .collect()
        };
        let three = txs(3);
        let six = txs(6);
        let mut odd_leaf_duplicated = three.clone();
        odd_leaf_duplicated.push(three[2].clone());
        let mut odd_subtree_duplicated = six.clone();
        odd_subtree_duplicated.extend([six[4].clone(), six[5].clone()]);

        for (nonce, genuine, forged_txs) in [
            (20, three, odd_leaf_duplicated),
            (21, six, odd_subtree_duplicated),
        ] {
            let inner = Arc::new(Mutex::new(InnerState::default()));
            let (handle, _outbound_rx) = test_handle(&inner);
            let requested = canonical_block_with(nonce, genuine);
            let mut forged = requested.clone();
            forged.transactions = forged_txs;
            // Every txid is genuine and the tree self-pairs the odd tail, so
            // the root, the header and the hash are all unchanged.
            assert_eq!(
                compute_merkle_root(&forged.transactions),
                requested.header.merkle_root
            );
            assert!(validate_inbound_block_shape(&forged, "testnet").is_ok());

            handle
                .request_block_for_dependency(&requested.hash)
                .expect("broadcast getblock");
            pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);

            assert!(dispatch_generic(&inner, &forged).is_none());
            {
                let guard = inner.lock().unwrap();
                assert_eq!(guard.inbound_unique_block_budget_shed_total, 1);
                assert!(
                    guard
                        .generic_getblock_registrations
                        .contains_key(&requested.hash),
                    "a duplicate-transaction forgery must not consume the request"
                );
                assert!(
                    !inbound_block_recently_seen(
                        &guard,
                        &message_id_for_block(&requested),
                        now_unix()
                    ),
                    "a duplicate-transaction forgery must not mark the hash seen"
                );
            }

            let delivered = dispatch_generic(&inner, &requested).expect("genuine answer admitted");
            assert_eq!(delivered.transactions.len(), requested.transactions.len());
            assert_eq!(
                inner.lock().unwrap().inbound_unique_block_budget_shed_total,
                1
            );
        }
    }

    #[test]
    fn generic_exemption_requires_transaction_bodies_bound_to_their_txids() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, _outbound_rx) = test_handle(&inner);
        let requested = canonical_block_with(
            7,
            vec![
                txid_bound_transaction(TRANSACTION_VERSION_V1, 1),
                txid_bound_transaction(TRANSACTION_VERSION_V2, 2),
            ],
        );
        handle
            .request_block_for_dependency(&requested.hash)
            .expect("broadcast getblock");
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);

        // Each forgery keeps every txid, so the merkle root and block hash
        // still match and the shape check passes; only the bodies differ.
        let mut v1_outputs_changed = requested.clone();
        v1_outputs_changed.transactions[0].outputs[0].amount += 1;
        let mut v2_nonce_changed = requested.clone();
        v2_nonce_changed.transactions[1].nonce += 1;
        // A v2 txid recomputed under another chain id is not this chain's.
        let mut v2_other_chain = requested.clone();
        v2_other_chain.transactions[1].txid =
            compute_txid_v2(&v2_other_chain.transactions[1], "other-chain").unwrap();
        // Unknown transaction versions are never treated as bound.
        let mut unknown_version = requested.clone();
        unknown_version.transactions[0].version = 99;
        for forged in [v1_outputs_changed, v2_nonce_changed, unknown_version] {
            assert_eq!(forged.hash, requested.hash);
            assert!(dispatch_generic(&inner, &forged).is_none());
        }
        let v2_other_chain = canonical_block_with(8, v2_other_chain.transactions);
        handle
            .request_block_for_dependency(&v2_other_chain.hash)
            .expect("broadcast getblock");
        assert!(dispatch_generic(&inner, &v2_other_chain).is_none());

        {
            let guard = inner.lock().unwrap();
            assert_eq!(guard.inbound_unique_block_budget_shed_total, 4);
            assert!(
                guard
                    .generic_getblock_registrations
                    .contains_key(&requested.hash),
                "forged bodies must not consume the request"
            );
            assert!(
                !inbound_block_recently_seen(&guard, &message_id_for_block(&requested), now_unix()),
                "forged bodies must not mark the requested hash seen"
            );
        }

        // The genuine block for the requested hash still bypasses the budget.
        let delivered = dispatch_generic(&inner, &requested).expect("genuine answer admitted");
        assert_eq!(delivered.transactions[0].outputs[0].amount, 1_000);
        assert_eq!(delivered.transactions[1].nonce, 2);
        assert_eq!(
            inner.lock().unwrap().inbound_unique_block_budget_shed_total,
            4
        );
    }

    #[test]
    fn generic_exemption_fails_closed_for_noncanonical_hash_or_merkle_root() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, mut outbound_rx) = test_handle(&inner);

        // A non-canonical hash is still requested, but never registered.
        handle
            .request_block_for_dependency(&"generic-recovery".to_string())
            .expect("broadcast getblock");
        assert!(matches!(
            outbound_rx.try_recv(),
            Ok(OutboundMessage::GetBlock(hash)) if hash == "generic-recovery"
        ));
        assert!(inner
            .lock()
            .unwrap()
            .generic_getblock_registrations
            .is_empty());

        // A canonical hash over a non-canonical merkle root leaves the body
        // unbound, so its answer is not exempt even though it was requested.
        let mut header = canonical_block(5).header;
        header.merkle_root = "mr".into();
        let unbound_body = Block {
            hash: compute_block_hash(&header),
            header,
            transactions: vec![],
        };
        handle
            .request_block_for_dependency(&unbound_body.hash)
            .expect("broadcast getblock");
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);

        assert!(dispatch_generic(&inner, &sample_block("generic-recovery")).is_none());
        assert!(dispatch_generic(&inner, &unbound_body).is_none());
        assert_eq!(
            inner.lock().unwrap().inbound_unique_block_budget_shed_total,
            2
        );
    }

    fn canonical_hash(i: usize) -> String {
        format!("{i:064x}")
    }

    fn closed_handle(inner: &Arc<Mutex<InnerState>>) -> Libp2pHandle {
        let (handle, outbound_rx) = test_handle(inner);
        drop(outbound_rx);
        handle
    }

    fn requested_at(inner: &Arc<Mutex<InnerState>>, hash: &str) -> Option<u64> {
        registration_of(inner, hash).map(|registration| registration.requested_at_unix)
    }

    fn registration_of(
        inner: &Arc<Mutex<InnerState>>,
        hash: &str,
    ) -> Option<GenericGetblockRegistration> {
        inner
            .lock()
            .unwrap()
            .generic_getblock_registrations
            .get(hash)
            .copied()
    }

    fn registration_at(requested_at_unix: u64) -> GenericGetblockRegistration {
        GenericGetblockRegistration {
            requested_at_unix,
            id: 0,
        }
    }

    #[test]
    fn generic_getblock_send_and_registration_commit_or_roll_back_together() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (open, mut outbound_rx) = test_handle(&inner);
        let closed = closed_handle(&inner);
        let h = canonical_hash(1);

        open.enqueue_generic_getblock(&h, 1_000, true)
            .expect("send");
        assert!(matches!(outbound_rx.try_recv(), Ok(OutboundMessage::GetBlock(x)) if x == h));
        assert_eq!(requested_at(&inner, &h), Some(1_000));

        // A failed retry restores the live previous timestamp and the queue
        // accounting, and counts no request.
        assert!(closed.enqueue_generic_getblock(&h, 1_050, true).is_err());
        assert_eq!(requested_at(&inner, &h), Some(1_000));
        {
            let guard = inner.lock().unwrap();
            assert_eq!(guard.queued_messages, 1);
            assert_eq!(guard.queued_block_messages, 1);
            assert_eq!(guard.getblock_requests_sent_total, 1);
        }

        // A failed first request leaves no entry.
        let fresh = canonical_hash(2);
        assert!(closed
            .enqueue_generic_getblock(&fresh, 1_050, true)
            .is_err());
        assert_eq!(requested_at(&inner, &fresh), None);

        // A failed retry never restores an expired previous record.
        let stale = canonical_hash(3);
        inner
            .lock()
            .unwrap()
            .generic_getblock_registrations
            .insert(stale.clone(), registration_at(1_000));
        let later = 1_000 + GENERIC_GETBLOCK_REQUEST_TTL_SECS + 1;
        assert!(closed
            .enqueue_generic_getblock(&stale, later, true)
            .is_err());
        assert_eq!(requested_at(&inner, &stale), None);

        // A non-canonical hash is sent but not registered.
        open.enqueue_generic_getblock(&"generic-recovery".to_string(), 1_000, true)
            .expect("send");
        assert_eq!(requested_at(&inner, "generic-recovery"), None);
    }

    #[test]
    fn failed_generic_getblock_retry_and_answer_leave_no_record_in_either_order() {
        // With registration, send and rollback in one critical section, a
        // retry and an answer for the same hash are serialized; both orders
        // must end with the request consumed.
        for answer_first in [true, false] {
            let inner = Arc::new(Mutex::new(InnerState::default()));
            let (open, _outbound_rx) = test_handle(&inner);
            let closed = closed_handle(&inner);
            let block = canonical_block(20);
            open.request_block_for_dependency(&block.hash)
                .expect("send");
            pin_unique_block_window(&inner, 0);

            if answer_first {
                assert!(dispatch_generic(&inner, &block).is_some());
                assert!(closed.request_block_for_dependency(&block.hash).is_err());
            } else {
                assert!(closed.request_block_for_dependency(&block.hash).is_err());
                assert!(dispatch_generic(&inner, &block).is_some());
            }
            assert_eq!(
                requested_at(&inner, &block.hash),
                None,
                "answer_first={answer_first}"
            );
        }
    }

    #[test]
    fn failed_generic_getblock_never_overfills_the_table() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let closed = closed_handle(&inner);
        let len = |inner: &Arc<Mutex<InnerState>>| {
            inner.lock().unwrap().generic_getblock_registrations.len()
        };
        for i in 0..MAX_TRACKED_GENERIC_GETBLOCK_REQUESTS {
            record_generic_getblock_request(&mut inner.lock().unwrap(), &canonical_hash(i), 1_000);
        }

        // Full table: a new hash is not tracked, and its failure removes nothing.
        let new_hash = canonical_hash(MAX_TRACKED_GENERIC_GETBLOCK_REQUESTS);
        assert!(closed
            .enqueue_generic_getblock(&new_hash, 1_000, true)
            .is_err());
        assert_eq!(len(&inner), MAX_TRACKED_GENERIC_GETBLOCK_REQUESTS);
        assert_eq!(requested_at(&inner, &new_hash), None);

        // Full table: a failed retry of a tracked hash keeps its old timestamp.
        assert!(closed
            .enqueue_generic_getblock(&canonical_hash(0), 1_010, true)
            .is_err());
        assert_eq!(requested_at(&inner, &canonical_hash(0)), Some(1_000));
        assert_eq!(len(&inner), MAX_TRACKED_GENERIC_GETBLOCK_REQUESTS);

        // Everything expired: the retry prunes, then rolls back to nothing.
        let later = 1_000 + GENERIC_GETBLOCK_REQUEST_TTL_SECS + 1;
        assert!(closed
            .enqueue_generic_getblock(&canonical_hash(0), later, true)
            .is_err());
        assert_eq!(len(&inner), 0);
    }

    #[test]
    fn concurrent_generic_getblock_requests_and_answers_keep_invariants() {
        const THREADS: usize = 8;
        const ROUNDS: usize = 200;
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (open, outbound_rx) = test_handle(&inner);
        let closed = closed_handle(&inner);
        let blocks: Vec<Block> = (0..4).map(|n| canonical_block(100 + n)).collect();
        let sent = std::sync::atomic::AtomicU64::new(0);

        std::thread::scope(|scope| {
            for t in 0..THREADS {
                let (open, closed, inner, blocks, sent) = (&open, &closed, &inner, &blocks, &sent);
                scope.spawn(move || {
                    for round in 0..ROUNDS {
                        let block = &blocks[(t + round) % blocks.len()];
                        match (t + round) % 3 {
                            0 => {
                                if open.request_block_for_dependency(&block.hash).is_ok() {
                                    sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                }
                            }
                            1 => assert!(closed.request_block_for_dependency(&block.hash).is_err()),
                            _ => {
                                dispatch_generic(inner, block);
                            }
                        }
                    }
                });
            }
        });

        let guard = inner.lock().unwrap();
        let sent = sent.load(std::sync::atomic::Ordering::Relaxed);
        assert!(guard.generic_getblock_registrations.len() <= blocks.len());
        assert_eq!(guard.getblock_requests_sent_total, sent);
        assert_eq!(guard.queued_block_messages, sent as usize);
        drop(outbound_rx);
    }

    #[test]
    fn expired_generic_getblock_request_no_longer_bypasses_budget() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let expired = canonical_block(4);
        inner.lock().unwrap().generic_getblock_registrations.insert(
            expired.hash.clone(),
            registration_at(now_unix().saturating_sub(GENERIC_GETBLOCK_REQUEST_TTL_SECS + 5)),
        );
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);

        assert!(dispatch_generic(&inner, &expired).is_none());
        assert_eq!(
            inner.lock().unwrap().inbound_unique_block_budget_shed_total,
            1
        );
    }

    #[test]
    fn generic_getblock_request_tracking_expires_prunes_and_is_bounded() {
        let ttl = GENERIC_GETBLOCK_REQUEST_TTL_SECS;
        let mut state = InnerState::default();
        record_generic_getblock_request(&mut state, "old", 1_000);
        assert!(generic_getblock_recently_requested(
            &state,
            "old",
            1_000 + ttl
        ));
        assert!(!generic_getblock_recently_requested(
            &state,
            "old",
            1_000 + ttl + 1
        ));
        record_generic_getblock_request(&mut state, "new", 1_000 + ttl + 1);
        assert!(!state.generic_getblock_registrations.contains_key("old"));

        let mut state = InnerState::default();
        for i in 0..MAX_TRACKED_GENERIC_GETBLOCK_REQUESTS {
            record_generic_getblock_request(&mut state, &format!("h{i}"), 5_000);
        }
        record_generic_getblock_request(&mut state, "overflow", 5_000);
        assert!(!state
            .generic_getblock_registrations
            .contains_key("overflow"));
        assert_eq!(
            state.generic_getblock_registrations.len(),
            MAX_TRACKED_GENERIC_GETBLOCK_REQUESTS
        );
        // A known hash is refreshed even when the table is full.
        record_generic_getblock_request(&mut state, "h0", 5_010);
        assert_eq!(
            state.generic_getblock_registrations["h0"].requested_at_unix,
            5_010
        );
    }

    #[test]
    fn unique_block_budget_covers_uncorrelated_block_data() {
        for request_hash in [None, Some("budget-blockdata".to_string())] {
            let inner = Arc::new(Mutex::new(InnerState::default()));
            pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
            let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
            let wire = serde_json::to_vec(&NetworkMessage::BlockData {
                chain_id: "testnet".into(),
                block: Some(sample_block("budget-blockdata")),
                request_id: None,
                request_hash: request_hash.clone(),
            })
            .expect("serialize block data");

            dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);

            assert!(
                inbound_rx.try_recv().is_err(),
                "request_hash {request_hash:?} must not bypass the budget"
            );
            let guard = inner.lock().unwrap();
            assert_eq!(guard.inbound_unique_block_budget_shed_total, 1);
        }
    }

    #[test]
    fn forwarded_block_event_uses_authenticated_transport_peer_for_recovery() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let mut block = sample_block("forwarded-block");
        block.hash = protocol_block_hash(&block.header, "testnet").expect("block hash");
        let wire = serde_json::to_vec(&NetworkMessage::NewBlock {
            chain_id: "testnet".into(),
            block: block.clone(),
        })
        .expect("serialize forwarded block");

        dispatch_network_message_with_transport_peer(
            "testnet",
            &wire,
            Some("original-author"),
            Some("direct-neighbour"),
            &inner,
            &inbound_tx,
        );

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block {
                peer_id: Some(peer),
                block: received,
            }) if peer == "direct-neighbour" && received.hash == block.hash
        ));
        let guard = inner.lock().unwrap();
        let entry = guard
            .inbound_seen_cache
            .get(&message_id_for_block(&block))
            .expect("block provenance");
        assert_eq!(entry.peer_source.as_deref(), Some("original-author"));
    }

    #[test]
    fn same_tx_from_two_peers_is_accepted_once() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let tx = sample_tx("dedupe-tx");
        let wire = serde_json::to_vec(&NetworkMessage::NewTransaction {
            chain_id: "testnet".into(),
            transaction: tx.clone(),
        })
        .expect("serialize tx");

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        dispatch_network_message("testnet", &wire, Some("peer-b"), &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Transaction(received)) if received.txid == tx.txid
        ));
        assert!(inbound_rx.try_recv().is_err());
        let guard = inner.lock().unwrap();
        assert_eq!(guard.tx_inbound_accepted, 1);
        assert_eq!(guard.tx_inbound_duplicate, 1);
        let entry = guard.inbound_seen_cache.get("tx:dedupe-tx").unwrap();
        assert_eq!(entry.txid.as_deref(), Some("dedupe-tx"));
    }

    #[test]
    fn rebroadcast_does_not_loop_forever() {
        let (handle, _inbound_rx) = MemoryP2pHandle::new("testnet".into(), vec!["peer-a".into()]);
        let block = sample_block("loop-block");

        for _ in 0..32 {
            handle
                .broadcast_block(&block)
                .expect("broadcast should not fail");
        }

        let status = handle.status().expect("status should be available");
        assert_eq!(status.broadcasted_messages, 1);
        assert_eq!(status.outbound_duplicates_suppressed, 31);
        assert_eq!(status.relay_loop_prevented, 31);
    }

    #[test]
    fn inventory_requests_only_unknown_hashes() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        {
            let mut guard = inner.lock().unwrap();
            guard.known_block_hashes.insert("known-block".into());
        }
        let wire = serde_json::to_vec(&NetworkMessage::InvBlock {
            chain_id: "testnet".into(),
            hashes: vec![
                "known-block".into(),
                "new-block".into(),
                "new-block-2".into(),
            ],
        })
        .expect("serialize inventory");

        dispatch_network_message("testnet", &wire, Some("peer-inv"), &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::BlockInventory { hashes })
                if hashes == vec!["new-block".to_string(), "new-block-2".to_string()]
        ));
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inv_blocks_received, 1);
        assert_eq!(guard.inv_hashes_known, 1);
        assert_eq!(guard.inv_hashes_requested, 2);
    }

    #[test]
    fn inventory_request_fanout_is_capped() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let hashes = (0..MAX_INV_BLOCK_REQUEST_FANOUT + 10)
            .map(|idx| format!("inv-{idx}"))
            .collect::<Vec<_>>();
        let wire = serde_json::to_vec(&NetworkMessage::InvBlock {
            chain_id: "testnet".into(),
            hashes,
        })
        .expect("serialize inventory");

        dispatch_network_message("testnet", &wire, Some("peer-inv"), &inner, &inbound_tx);

        let requested = match inbound_rx.try_recv() {
            Ok(InboundEvent::BlockInventory { hashes }) => hashes.len(),
            other => panic!("expected block inventory event, got {other:?}"),
        };
        assert_eq!(requested, MAX_INV_BLOCK_REQUEST_FANOUT);
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inv_hashes_requested, MAX_INV_BLOCK_REQUEST_FANOUT);
        assert_eq!(
            guard.last_drop_reason.as_deref(),
            Some("inv_block_request_fanout_capped")
        );
    }

    #[test]
    fn peer_score_decreases_on_invalid_message() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, _inbound_rx) = crate::inbound_channel();

        dispatch_network_message(
            "testnet",
            b"not-json",
            Some("peer-invalid"),
            &inner,
            &inbound_tx,
        );

        let guard = inner.lock().unwrap();
        let health = guard.peer_book.get("peer-invalid").expect("peer health");
        assert!(health.score < 100);
        assert_eq!(health.fail_streak, 1);
        assert_eq!(guard.inbound_decode_failed, 1);
    }

    #[test]
    fn peer_score_recovers_after_good_behavior() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, _inbound_rx) = crate::inbound_channel();
        dispatch_network_message(
            "testnet",
            b"not-json",
            Some("peer-recover"),
            &inner,
            &inbound_tx,
        );
        let after_bad = inner
            .lock()
            .unwrap()
            .peer_book
            .get("peer-recover")
            .unwrap()
            .score;
        let wire = serde_json::to_vec(&NetworkMessage::NewTransaction {
            chain_id: "testnet".into(),
            transaction: Transaction {
                txid: "recover-tx".into(),
                version: 1,
                inputs: vec![],
                outputs: vec![],
                fee: 10,
                nonce: 1,
            },
        })
        .expect("serialize tx");

        dispatch_network_message("testnet", &wire, Some("peer-recover"), &inner, &inbound_tx);

        let guard = inner.lock().unwrap();
        let health = guard.peer_book.get("peer-recover").expect("peer health");
        assert!(health.score > after_bad);
        assert_eq!(guard.tx_inbound_accepted, 1);
    }

    #[test]
    fn repeated_chain_id_mismatch_suppresses_peer() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, _inbound_rx) = crate::inbound_channel();
        let wire = serde_json::to_vec(&NetworkMessage::NewTransaction {
            chain_id: "wrongnet".into(),
            transaction: Transaction {
                txid: "wrong-chain-tx".into(),
                version: 1,
                inputs: vec![],
                outputs: vec![],
                fee: 10,
                nonce: 1,
            },
        })
        .expect("serialize tx");

        for _ in 0..3 {
            dispatch_network_message(
                "testnet",
                &wire,
                Some("peer-wrong-chain"),
                &inner,
                &inbound_tx,
            );
        }

        let guard = inner.lock().unwrap();
        let health = guard
            .peer_book
            .get("peer-wrong-chain")
            .expect("peer health");
        assert!(health.score < 100);
        assert!(!health.connected);
        assert!(!health.chain_id_compatible);
        assert!(health.suppressed_until_unix > now_unix());
        assert_eq!(health.chain_mismatch_streak, 3);
    }

    #[test]
    fn compatible_connected_peers_exclude_chain_mismatch_peers() {
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            chain_id: "testnet".into(),
            connection_slot_budget: 8,
            ..InnerState::default()
        };
        state.peer_book.insert(
            "peer-compatible".into(),
            PeerHealth {
                connected: true,
                remote_chain_id: Some("testnet".into()),
                chain_id_compatible: true,
                last_seen_unix: Some(now_unix()),
                ..PeerHealth::default()
            },
        );
        state.peer_book.insert(
            "peer-wrong-chain".into(),
            PeerHealth {
                connected: true,
                remote_chain_id: Some("wrongnet".into()),
                chain_id_compatible: false,
                last_seen_unix: Some(now_unix()),
                ..PeerHealth::default()
            },
        );

        state.active_connections.insert("peer-compatible".into(), 1);
        state
            .active_connections
            .insert("peer-wrong-chain".into(), 1);

        refresh_connected_peers_from_health(&mut state);

        assert_eq!(state.connected_peers, vec!["peer-compatible".to_string()]);
    }

    #[test]
    fn indirect_gossip_author_does_not_become_a_connected_transport_peer() {
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            ..InnerState::default()
        };
        let peer = "peer-indirect-gossip";
        score_peer_message_outcome(&mut state, peer, PeerMessageOutcome::ValidRelay, now_unix());

        refresh_connected_peers_from_health(&mut state);
        let recovery = peer_recovery_snapshot(&state).13;

        assert!(state
            .peer_book
            .get(peer)
            .is_some_and(|health| !health.connected));
        assert!(state.connected_peers.is_empty());
        assert!(recovery
            .iter()
            .any(|entry| entry.peer_id == peer && !entry.connected && !entry.eligible_for_sync));
    }

    #[test]
    fn real_transport_session_controls_connected_and_selected_sync_surfaces() {
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            sync_selection_stickiness_secs: 30,
            ..InnerState::default()
        };
        let peer = "peer-direct-session";
        state.peer_book.insert(
            peer.into(),
            PeerHealth {
                connected: true,
                chain_id_compatible: true,
                ..PeerHealth::default()
            },
        );
        state.active_connections.insert(peer.into(), 1);

        refresh_connected_peers_from_health(&mut state);
        let ranked = sync_candidates_snapshot(&state);
        assert_eq!(state.connected_peers, vec![peer.to_string()]);
        assert_eq!(
            update_selected_sync_peer(&mut state, &ranked, now_unix()).as_deref(),
            Some(peer)
        );

        state.active_connections.clear();
        refresh_connected_peers_from_health(&mut state);
        let ranked = sync_candidates_snapshot(&state);
        assert!(state.connected_peers.is_empty());
        assert_eq!(
            update_selected_sync_peer(&mut state, &ranked, now_unix()),
            None
        );
    }

    #[test]
    fn per_peer_inbound_message_budget_rate_limits_noisy_peer() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, _inbound_rx) = crate::inbound_channel();
        let wire = encode_network_message_for_transport(
            &inner,
            &NetworkMessage::GetTips {
                chain_id: "testnet".into(),
                inventory: None,
            },
        )
        .expect("serialize get tips");

        for _ in 0..=PEER_MAX_INBOUND_MESSAGES_PER_WINDOW {
            dispatch_network_message("testnet", &wire, Some("peer-noisy"), &inner, &inbound_tx);
        }

        let guard = inner.lock().unwrap();
        assert!(guard.peer_message_rate_limited_count >= 1);
        assert_eq!(
            guard.last_drop_reason.as_deref(),
            Some("peer_inbound_rate_limited")
        );
        assert!(guard.peer_book.get("peer-noisy").unwrap().score < PEER_SCORE_MAX);
    }

    #[test]
    fn duplicate_block_announcement_is_ignored() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let wire = serde_json::to_vec(&NetworkMessage::NewBlockHash {
            chain_id: "testnet".into(),
            hash: "block-x".into(),
        })
        .expect("serialize block announcement");

        dispatch_network_message("testnet", &wire, None, &inner, &inbound_tx);
        dispatch_network_message("testnet", &wire, None, &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::BlockAnnouncement { .. })
        ));
        assert!(inbound_rx.try_recv().is_err());
    }

    #[test]
    fn unknown_block_announcement_can_be_observed_for_get_block_flow() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let wire = serde_json::to_vec(&NetworkMessage::BlockAnnounce {
            chain_id: "testnet".into(),
            hash: "unknown-block".into(),
        })
        .expect("serialize block announce");

        dispatch_network_message("testnet", &wire, None, &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::BlockAnnouncement { hash }) if hash == "unknown-block"
        ));
    }

    #[test]
    fn full_block_fallback_and_new_block_share_canonical_shape_validation() {
        let invalid = Block {
            hash: "00".repeat(32),
            header: pulsedag_core::types::BlockHeader {
                version: 1,
                parents: vec!["11".repeat(32)],
                timestamp: 1,
                difficulty: 1,
                nonce: 1,
                merkle_root: compute_merkle_root(&[]),
                state_root: "22".repeat(32),
                blue_score: 1,
                height: 1,
            },
            transactions: vec![],
        };

        let new_block_inner = Arc::new(Mutex::new(InnerState::default()));
        let (new_block_tx, mut new_block_rx) = crate::inbound_channel();
        let new_block_wire = serde_json::to_vec(&NetworkMessage::NewBlock {
            chain_id: "testnet".into(),
            block: invalid.clone(),
        })
        .expect("serialize invalid new block");
        dispatch_network_message(
            "testnet",
            &new_block_wire,
            Some("peer-a"),
            &new_block_inner,
            &new_block_tx,
        );

        let fallback_inner = Arc::new(Mutex::new(InnerState::default()));
        let (fallback_tx, mut fallback_rx) = crate::inbound_channel();
        let fallback_wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(invalid.clone()),
            request_id: None,
            request_hash: Some(invalid.hash.clone()),
        })
        .expect("serialize invalid fallback block data");
        dispatch_network_message(
            "testnet",
            &fallback_wire,
            Some("peer-a"),
            &fallback_inner,
            &fallback_tx,
        );

        assert!(new_block_rx.try_recv().is_err());
        assert!(fallback_rx.try_recv().is_err());

        let new_block_guard = new_block_inner.lock().unwrap();
        let fallback_guard = fallback_inner.lock().unwrap();
        assert_eq!(new_block_guard.invalid_blocks_received, 1);
        assert_eq!(fallback_guard.invalid_blocks_received, 1);
        assert_eq!(
            new_block_guard.last_drop_reason.as_deref(),
            Some("invalid_block_block_hash_mismatch")
        );
        assert_eq!(
            fallback_guard.last_drop_reason.as_deref(),
            Some("invalid_block_data_block_hash_mismatch")
        );
    }

    #[test]
    fn block_data_message_delivers_full_block_to_acceptance_path() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let block = Block {
            hash: "block-data-1".into(),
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
        };
        let wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(block.clone()),
            request_id: None,
            request_hash: Some(block.hash.clone()),
        })
        .expect("serialize block data");

        dispatch_network_message("testnet", &wire, None, &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block { block: received, .. }) if received.hash == block.hash
        ));
    }

    #[test]
    fn block_data_chain_id_mismatch_is_dropped_before_node_acceptance() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let block = Block {
            hash: "wrong-chain-block".into(),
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
        };
        let wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "wrongnet".into(),
            block: Some(block),
            request_id: None,
            request_hash: None,
        })
        .expect("serialize block data");

        dispatch_network_message("testnet", &wire, None, &inner, &inbound_tx);

        assert!(inbound_rx.try_recv().is_err());
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_chain_mismatch_dropped, 1);
        assert_eq!(
            guard.last_drop_reason.as_deref(),
            Some("chain_mismatch_block_data")
        );
    }

    #[test]
    fn v2_2_12_block_chain_id_mismatches_are_dropped_and_counted() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let block = Block {
            hash: "foreign-block".into(),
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
            transactions: vec![],
        };
        let messages = [
            serde_json::to_vec(&NetworkMessage::NewBlock {
                chain_id: "wrongnet".into(),
                block: block.clone(),
            })
            .expect("serialize wrong-chain block"),
            serde_json::to_vec(&NetworkMessage::BlockAnnounce {
                chain_id: "wrongnet".into(),
                hash: block.hash.clone(),
            })
            .expect("serialize wrong-chain announce"),
            serde_json::to_vec(&NetworkMessage::BlockData {
                chain_id: "wrongnet".into(),
                block: Some(block),
                request_id: None,
                request_hash: None,
            })
            .expect("serialize wrong-chain blockdata"),
        ];

        for wire in messages {
            dispatch_network_message("testnet", &wire, Some("peer-wrong"), &inner, &inbound_tx);
        }

        assert!(inbound_rx.try_recv().is_err());
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_chain_mismatch_dropped, 3);
        assert_eq!(guard.inbound_messages, 0);
        assert_eq!(
            guard.last_drop_reason.as_deref(),
            Some("chain_mismatch_block_data")
        );
    }

    #[test]
    fn v2_2_12_duplicate_blockdata_is_delivered_once_and_counted() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let block = Block {
            hash: "duplicate-blockdata".into(),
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
            transactions: vec![],
        };
        let wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(block.clone()),
            request_id: None,
            request_hash: Some(block.hash.clone()),
        })
        .expect("serialize block data");

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        dispatch_network_message("testnet", &wire, Some("peer-b"), &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block { block: received, .. }) if received.hash == block.hash
        ));
        assert!(inbound_rx.try_recv().is_err());
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_messages, 1);
        assert_eq!(guard.inbound_duplicates_suppressed, 1);
        assert_eq!(
            guard.last_drop_reason.as_deref(),
            Some("duplicate_block_data")
        );
    }

    #[test]
    fn correlated_blockdata_reenters_acceptance_after_prior_generic_relay() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let block = Block {
            hash: "correlated-recovery-block".into(),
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
            transactions: vec![],
        };

        let generic_wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(block.clone()),
            request_id: None,
            request_hash: Some(block.hash.clone()),
        })
        .expect("serialize generic block data");
        dispatch_network_message(
            "testnet",
            &generic_wire,
            Some("peer-a"),
            &inner,
            &inbound_tx,
        );
        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block { block: received, .. }) if received.hash == block.hash
        ));

        let request_id = "selected-recovery-request".to_string();
        inner.lock().unwrap().outstanding_getblock_requests.insert(
            request_id.clone(),
            OutstandingGetBlockRequest {
                request_id: request_id.clone(),
                target_peer_id: "peer-a".into(),
                block_hash: block.hash.clone(),
                completed: false,
            },
        );
        let correlated_wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(block.clone()),
            request_id: Some(request_id),
            request_hash: Some(block.hash.clone()),
        })
        .expect("serialize correlated block data");
        dispatch_network_message(
            "testnet",
            &correlated_wire,
            Some("peer-a"),
            &inner,
            &inbound_tx,
        );

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block { block: received, .. }) if received.hash == block.hash
        ));
        assert!(inbound_rx.try_recv().is_err());

        let guard = inner.lock().unwrap();
        assert_eq!(guard.getblock_responses_correlated_total, 1);
        assert_eq!(guard.peer_addressed_getblock_response_total, 1);
        assert_eq!(guard.duplicate_correlated_response_total, 0);
        assert_eq!(guard.inbound_duplicates_suppressed, 0);
        assert_eq!(guard.duplicate_blocks_received, 1);
        assert_eq!(guard.inbound_messages, 2);
    }

    #[test]
    fn peer_addressed_blockdata_requires_exact_request_peer_and_hash() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let block = Block {
            hash: "correlated-exact-block".into(),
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
            transactions: vec![],
        };
        let request_id = "correlated-exact-request".to_string();
        inner.lock().unwrap().outstanding_getblock_requests.insert(
            request_id.clone(),
            OutstandingGetBlockRequest {
                request_id: request_id.clone(),
                target_peer_id: "peer-a".into(),
                block_hash: block.hash.clone(),
                completed: false,
            },
        );

        let exact_wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(block.clone()),
            request_id: Some(request_id.clone()),
            request_hash: Some(block.hash.clone()),
        })
        .expect("serialize exact correlated block data");
        dispatch_network_message("testnet", &exact_wire, Some("peer-b"), &inner, &inbound_tx);
        assert!(inbound_rx.try_recv().is_err());
        {
            let guard = inner.lock().unwrap();
            assert_eq!(guard.wrong_peer_response_total, 1);
            assert_eq!(
                guard.last_drop_reason.as_deref(),
                Some("uncorrelated_block_data_response")
            );
            assert!(
                !guard
                    .outstanding_getblock_requests
                    .get(&request_id)
                    .unwrap()
                    .completed
            );
        }

        let wrong_hash_wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(block.clone()),
            request_id: Some(request_id.clone()),
            request_hash: Some("other-hash".into()),
        })
        .expect("serialize wrong-hash correlated block data");
        dispatch_network_message(
            "testnet",
            &wrong_hash_wire,
            Some("peer-a"),
            &inner,
            &inbound_tx,
        );
        assert!(inbound_rx.try_recv().is_err());

        let missing_hash_wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(block.clone()),
            request_id: Some(request_id.clone()),
            request_hash: None,
        })
        .expect("serialize missing-hash correlated block data");
        dispatch_network_message(
            "testnet",
            &missing_hash_wire,
            Some("peer-a"),
            &inner,
            &inbound_tx,
        );
        assert!(inbound_rx.try_recv().is_err());
        {
            let guard = inner.lock().unwrap();
            assert_eq!(guard.wrong_hash_response_total, 2);
            assert!(
                !guard
                    .outstanding_getblock_requests
                    .get(&request_id)
                    .unwrap()
                    .completed
            );
        }

        dispatch_network_message("testnet", &exact_wire, Some("peer-a"), &inner, &inbound_tx);
        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block { block: received, .. }) if received.hash == block.hash
        ));
        assert!(inbound_rx.try_recv().is_err());

        let guard = inner.lock().unwrap();
        assert_eq!(guard.getblock_responses_correlated_total, 1);
        assert_eq!(guard.peer_addressed_getblock_response_total, 1);
        assert!(
            guard
                .outstanding_getblock_requests
                .get(&request_id)
                .unwrap()
                .completed
        );
    }

    #[test]
    fn peer_addressed_missing_blockdata_requires_exact_request_peer_and_hash() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let request_id = "missing-recovery-request".to_string();
        let block_hash = "missing-recovery-block".to_string();
        inner.lock().unwrap().outstanding_getblock_requests.insert(
            request_id.clone(),
            OutstandingGetBlockRequest {
                request_id: request_id.clone(),
                target_peer_id: "peer-a".into(),
                block_hash: block_hash.clone(),
                completed: false,
            },
        );
        let wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: None,
            request_id: Some(request_id.clone()),
            request_hash: Some(block_hash.clone()),
        })
        .expect("serialize correlated missing block data");

        dispatch_network_message("testnet", &wire, Some("peer-b"), &inner, &inbound_tx);
        assert!(inbound_rx.try_recv().is_err());
        {
            let guard = inner.lock().unwrap();
            assert_eq!(guard.wrong_peer_response_total, 1);
            assert!(
                !guard
                    .outstanding_getblock_requests
                    .get(&request_id)
                    .unwrap()
                    .completed
            );
        }

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::BlockDataMissing {
                hash: Some(hash),
                peer_id: Some(peer),
                request_id: Some(id),
            }) if hash == block_hash && peer == "peer-a" && id == request_id
        ));
        assert!(inbound_rx.try_recv().is_err());

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        assert!(inbound_rx.try_recv().is_err());

        let guard = inner.lock().unwrap();
        assert_eq!(guard.getblock_responses_correlated_total, 1);
        assert_eq!(guard.peer_addressed_getblock_response_total, 1);
        assert_eq!(guard.duplicate_correlated_response_total, 1);
        assert!(
            guard
                .outstanding_getblock_requests
                .get(&request_id)
                .unwrap()
                .completed
        );
    }

    #[test]
    fn tips_message_delivers_remote_tips_for_catchup_requests() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let wire = encode_network_message_for_transport(
            &inner,
            &NetworkMessage::Tips {
                chain_id: "testnet".into(),
                tips: vec!["remote-tip-1".into(), "remote-tip-2".into()],
                inventory: None,
            },
        )
        .expect("serialize tips");

        dispatch_network_message("testnet", &wire, None, &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Tips { tips }) if tips == vec!["remote-tip-1".to_string(), "remote-tip-2".to_string()]
        ));
    }

    #[test]
    fn getblock_message_delivers_missing_block_request() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let wire = serde_json::to_vec(&NetworkMessage::GetBlock {
            chain_id: "testnet".into(),
            hash: "missing-block".into(),
            request_id: None,
            requesting_peer_id: None,
            requested_peer_id: None,
            request_kind: Some("generic".into()),
        })
        .expect("serialize getblock");

        dispatch_network_message("testnet", &wire, None, &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::GetBlock { hash, .. }) if hash == "missing-block"
        ));
    }
}

#[cfg(test)]
mod deterministic_p2p_sync_coverage_tests {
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
}

#[cfg(test)]
mod task27_live_capability_io_tests {
    use super::*;
    use crate::messages::{
        attach_protocol_sync_carrier_v1, ProtocolMessageClassV1, ProtocolPeerRouteActionV1,
        ProtocolSyncCarrierV1, SelectedChainLocatorV1, P2P_DAG_SYNC_CONTRACT_VERSION,
        P2P_PROTOCOL_CAPABILITIES_VERSION,
    };
    use pulsedag_core::{
        ProtocolActivationIdentity, CONSENSUS_METADATA_SCHEMA_VERSION,
        GHOSTDAG_V1_FINALITY_POLICY_VERSION, GHOSTDAG_V1_ORDERING_VERSION,
    };

    const CHAIN_ID: &str = "task27-live-capability-io";

    fn capabilities() -> ProtocolCapabilitiesV1 {
        ProtocolCapabilitiesV1 {
            capabilities_version: P2P_PROTOCOL_CAPABILITIES_VERSION,
            protocol_identity: ProtocolActivationIdentity::activated_v2(
                CHAIN_ID.to_string(),
                "11".repeat(32),
                GHOSTDAG_V1_ORDERING_VERSION.to_string(),
            ),
            consensus_metadata_schema_version: CONSENSUS_METADATA_SCHEMA_VERSION,
            finality_policy_version: GHOSTDAG_V1_FINALITY_POLICY_VERSION.to_string(),
            supports_dag_frontier: true,
            supports_consensus_metadata: true,
            high_cadence_allowed: false,
        }
    }

    fn get_tips() -> NetworkMessage {
        NetworkMessage::GetTips {
            chain_id: CHAIN_ID.to_string(),
            inventory: None,
        }
    }

    #[test]
    fn unconfigured_codec_preserves_legacy_tip_bytes() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let message = get_tips();
        assert_eq!(
            encode_network_message_for_transport(&inner, &message).unwrap(),
            serde_json::to_vec(&message).unwrap()
        );
    }

    #[test]
    fn authenticated_carrier_authorizes_peer_after_explicit_local_configuration() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        {
            let mut guard = inner.lock().unwrap();
            guard.chain_id = CHAIN_ID.to_string();
            guard
                .protocol_capability_transport
                .configure_local_capabilities(CHAIN_ID, capabilities())
                .unwrap();
        }
        let mut remote = ProtocolCapabilityTransportV1::default();
        remote
            .configure_local_capabilities(CHAIN_ID, capabilities())
            .unwrap();
        let wire = remote.encode_tip_message(&get_tips()).unwrap();
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();

        dispatch_network_message(CHAIN_ID, &wire, Some("peer-v2"), &inner, &inbound_tx);

        assert!(matches!(inbound_rx.try_recv(), Ok(InboundEvent::GetTips)));
        let guard = inner.lock().unwrap();
        assert_eq!(
            guard
                .protocol_capability_transport
                .route("peer-v2", ProtocolMessageClassV1::ProtocolV2Sync)
                .action,
            ProtocolPeerRouteActionV1::SendProtocolV2
        );
    }

    #[test]
    fn forwarded_capability_does_not_authorize_transport_and_enforces_aggregate_budget() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        {
            let mut guard = inner.lock().unwrap();
            guard.chain_id = CHAIN_ID.to_string();
            guard
                .protocol_capability_transport
                .configure_local_capabilities(CHAIN_ID, capabilities())
                .unwrap();
        }
        let mut remote = ProtocolCapabilityTransportV1::default();
        remote
            .configure_local_capabilities(CHAIN_ID, capabilities())
            .unwrap();
        let wire = remote.encode_tip_message(&get_tips()).unwrap();
        let (inbound_tx, _inbound_rx) = crate::inbound_channel();

        // Each authenticated author remains below its own budget, while their aggregate
        // exceeds the budget of the one directly connected propagation peer.
        for author_index in 0..2 {
            let author = format!("peer-author-{author_index}");
            for _ in 0..(PEER_MAX_INBOUND_MESSAGES_PER_WINDOW / 2 + 1) {
                dispatch_network_message_with_transport_peer(
                    CHAIN_ID,
                    &wire,
                    Some(author.as_str()),
                    Some("peer-transport"),
                    &inner,
                    &inbound_tx,
                );
            }
        }

        let guard = inner.lock().unwrap();
        assert!(guard.peer_message_rate_limited_count >= 1);
        assert_eq!(
            guard.last_drop_reason.as_deref(),
            Some("transport_peer_inbound_rate_limited")
        );
        assert!(guard
            .peer_book
            .get("peer-transport")
            .and_then(|health| health.last_rate_limited_unix)
            .is_some());
        for author in ["peer-author-0", "peer-author-1"] {
            assert!(guard
                .peer_book
                .get(author)
                .and_then(|health| health.last_rate_limited_unix)
                .is_none());
        }
        assert_eq!(
            guard
                .protocol_capability_transport
                .route("peer-transport", ProtocolMessageClassV1::ProtocolV2Sync)
                .action,
            ProtocolPeerRouteActionV1::HoldForCapabilities
        );
        for author in ["peer-author-0", "peer-author-1"] {
            assert_eq!(
                guard
                    .protocol_capability_transport
                    .route(author, ProtocolMessageClassV1::ProtocolV2Sync)
                    .action,
                ProtocolPeerRouteActionV1::HoldForCapabilities
            );
        }
    }

    #[test]
    fn forwarded_tip_carrier_cannot_inherit_transport_protocol_authorization() {
        const LOCAL_PEER: &str = "local-peer";
        const TRANSPORT_PEER: &str = "peer-transport";
        const FORWARDED_AUTHOR: &str = "peer-author";

        let inner = Arc::new(Mutex::new(InnerState::default()));
        {
            let mut guard = inner.lock().unwrap();
            guard.chain_id = CHAIN_ID.to_string();
            guard.peer_id = LOCAL_PEER.to_string();
            guard.connected_peers.push(TRANSPORT_PEER.to_string());
            guard
                .protocol_capability_transport
                .configure_local_capabilities(CHAIN_ID, capabilities())
                .unwrap();

            let mut direct_neighbor = ProtocolCapabilityTransportV1::default();
            direct_neighbor
                .configure_local_capabilities(CHAIN_ID, capabilities())
                .unwrap();
            let direct_capabilities = direct_neighbor
                .encode_tip_message(&NetworkMessage::Tips {
                    chain_id: CHAIN_ID.to_string(),
                    tips: Vec::new(),
                    inventory: None,
                })
                .unwrap();
            guard
                .protocol_capability_transport
                .decode_from_peer(TRANSPORT_PEER, &direct_capabilities)
                .unwrap();
            assert!(protocol_sync_peer_is_authorized(&guard, TRANSPORT_PEER));
        }

        let mut forwarded_author = ProtocolCapabilityTransportV1::default();
        forwarded_author
            .configure_local_capabilities(CHAIN_ID, capabilities())
            .unwrap();
        let base = forwarded_author
            .encode_tip_message(&NetworkMessage::Tips {
                chain_id: CHAIN_ID.to_string(),
                tips: vec!["forwarded-tip".to_string()],
                inventory: None,
            })
            .unwrap();
        let wire = attach_protocol_sync_carrier_v1(
            &base,
            &ProtocolSyncCarrierV1 {
                target_peer_id: LOCAL_PEER.to_string(),
                wire: ProtocolSyncWireV1::SelectedChainLocator(SelectedChainLocatorV1 {
                    contract_version: P2P_DAG_SYNC_CONTRACT_VERSION,
                    protocol_identity: capabilities().protocol_identity,
                    selected_tip: "forwarded-tip".to_string(),
                    locator: vec!["forwarded-tip".to_string(), "ancestor".to_string()],
                }),
            },
        )
        .unwrap();
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();

        dispatch_network_message_with_transport_peer(
            CHAIN_ID,
            &wire,
            Some(FORWARDED_AUTHOR),
            Some(TRANSPORT_PEER),
            &inner,
            &inbound_tx,
        );

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Tips { tips }) if tips == vec!["forwarded-tip".to_string()]
        ));
        assert!(
            inbound_rx.try_recv().is_err(),
            "forwarded Tips carrier must not inherit the direct transport peer's protocol authorization"
        );
    }

    #[test]
    fn unauthenticated_carrier_cannot_create_peer_authorization() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        {
            let mut guard = inner.lock().unwrap();
            guard.chain_id = CHAIN_ID.to_string();
            guard
                .protocol_capability_transport
                .configure_local_capabilities(CHAIN_ID, capabilities())
                .unwrap();
        }
        let mut remote = ProtocolCapabilityTransportV1::default();
        remote
            .configure_local_capabilities(CHAIN_ID, capabilities())
            .unwrap();
        let wire = remote.encode_tip_message(&get_tips()).unwrap();
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();

        dispatch_network_message(CHAIN_ID, &wire, None, &inner, &inbound_tx);

        assert!(matches!(inbound_rx.try_recv(), Ok(InboundEvent::GetTips)));
        let guard = inner.lock().unwrap();
        assert!(guard
            .protocol_capability_transport
            .eligible_v2_peers()
            .is_empty());
    }

    #[test]
    fn authenticated_cross_chain_tip_preserves_chain_mismatch_accounting() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        {
            let mut guard = inner.lock().unwrap();
            guard.chain_id = CHAIN_ID.to_string();
            guard
                .protocol_capability_transport
                .configure_local_capabilities(CHAIN_ID, capabilities())
                .unwrap();
        }
        let wire = serde_json::to_vec(&NetworkMessage::GetTips {
            chain_id: "different-chain".to_string(),
            inventory: None,
        })
        .unwrap();
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();

        dispatch_network_message(
            CHAIN_ID,
            &wire,
            Some("peer-wrong-chain"),
            &inner,
            &inbound_tx,
        );

        assert!(inbound_rx.try_recv().is_err());
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_chain_mismatch_dropped, 1);
        assert_eq!(guard.inbound_decode_failed, 0);
        assert!(guard
            .protocol_capability_transport
            .eligible_v2_peers()
            .is_empty());
    }

    #[test]
    fn final_transport_disconnect_revokes_v2_authorization() {
        let peer_key = identity::Keypair::generate_ed25519();
        let peer_id = PeerId::from(peer_key.public());
        let peer = peer_id.to_string();
        let inner = Arc::new(Mutex::new(InnerState::default()));
        {
            let mut guard = inner.lock().unwrap();
            guard.chain_id = CHAIN_ID.to_string();
            guard.active_connections.insert(peer.clone(), 1);
            guard
                .protocol_capability_transport
                .configure_local_capabilities(CHAIN_ID, capabilities())
                .unwrap();
            let mut remote = ProtocolCapabilityTransportV1::default();
            remote
                .configure_local_capabilities(CHAIN_ID, capabilities())
                .unwrap();
            let wire = remote.encode_tip_message(&get_tips()).unwrap();
            guard
                .protocol_capability_transport
                .decode_from_peer(&peer, &wire)
                .unwrap();
        }

        let mut pending = HashSet::new();
        let mut next_redial = HashMap::new();
        let mut backoff = HashMap::new();
        assert!(handle_connection_closed(
            &inner,
            &mut pending,
            &mut next_redial,
            &mut backoff,
            &peer_id,
            "test-disconnect".to_string(),
            "outbound",
        ));

        let guard = inner.lock().unwrap();
        assert_eq!(
            guard
                .protocol_capability_transport
                .route(&peer, ProtocolMessageClassV1::ProtocolV2Sync)
                .action,
            ProtocolPeerRouteActionV1::HoldForCapabilities
        );
    }
}

#[cfg(test)]
mod real_swarm_daemon_response_lane_regressions {
    use super::*;
    use pulsedag_core::genesis::init_chain_state;

    fn approved_snapshot() -> DirectGetBlockAcceptedSnapshotV1 {
        let chain = init_chain_state("real-noise-daemon-lane-test".to_string());
        DirectGetBlockAcceptedSnapshotV1::from_accepted_chain(
            &chain,
            "real-noise-daemon-lane-test",
            &chain.dag.genesis_hash,
        )
        .unwrap()
    }

    #[test]
    fn daemon_snapshot_is_queued_only_on_block_lane_with_opaque_noise_ticket() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let mut queue = OutboundPriorityQueue::default();
        let snapshot = approved_snapshot();
        let peer = PeerId::from(identity::Keypair::generate_ed25519().public());
        let ticket = DirectGetBlockInboundTicketV1 {
            local_token: 17,
            block_hash: snapshot.requested_hash().to_string(),
            authenticated_remote: peer,
        };
        enqueue_outbound_message(
            &inner,
            &mut queue,
            OutboundMessage::DirectGetBlockAcceptedSnapshot {
                ticket: ticket.clone(),
                snapshot,
            },
        );
        let selected = pop_outbound_message(&inner, &mut queue);
        assert!(matches!(
            selected,
            Some(OutboundMessage::DirectGetBlockAcceptedSnapshot {
                ticket: ref found_ticket,
                snapshot: ref found_snapshot,
            }) if found_ticket == &ticket
                && found_snapshot.requested_hash() == ticket.block_hash
                && found_snapshot.block().is_some()
        ));
    }

    #[test]
    fn simulated_p2p_handle_rejects_real_noise_snapshot_without_channel() {
        let (memory, _inbound_rx) =
            MemoryP2pHandle::new("real-noise-daemon-lane-test".to_string(), Vec::new());
        let snapshot = approved_snapshot();
        let ticket = DirectGetBlockInboundTicketV1 {
            local_token: 1,
            block_hash: snapshot.requested_hash().to_string(),
            authenticated_remote: PeerId::from(identity::Keypair::generate_ed25519().public()),
        };
        assert!(memory
            .respond_authenticated_direct_getblock_snapshot(&ticket, snapshot)
            .is_err());
    }
}

#[cfg(test)]
mod direct_getblock_live_request_gate_regressions {
    use super::*;

    #[test]
    fn live_direct_sender_is_inactive_until_full_duplex_and_5n_rejoin_review() {
        // Prevent Clippy treating a compile-time constant assertion as a no-op.
        assert!(!std::hint::black_box(DIRECT_GETBLOCK_LIVE_REQUESTS_ENABLED));
    }
}

#[cfg(test)]
mod peer_addressed_getblock_local_id_regressions {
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
}

#[cfg(test)]
mod authenticated_remote_subscription_get_tips_retry_regressions {
    use super::should_retry_get_tips_on_remote_sync_subscription_v1;

    #[test]
    fn authenticated_remote_sync_subscription_retries_once_not_on_early_tcp_connect() {
        assert!(!should_retry_get_tips_on_remote_sync_subscription_v1(
            "pulse-rejoin",
            "pulse-rejoin-sync",
            false,
            false,
        ));
        assert!(should_retry_get_tips_on_remote_sync_subscription_v1(
            "pulse-rejoin",
            "pulse-rejoin-sync",
            true,
            false,
        ));
        assert!(!should_retry_get_tips_on_remote_sync_subscription_v1(
            "pulse-rejoin",
            "pulse-rejoin-sync",
            true,
            true,
        ));
    }

    #[test]
    fn unrelated_topics_and_other_chains_cannot_trigger_sync_replay() {
        for unrelated_topic in [
            "pulse-rejoin-blocks",
            "other-chain-sync",
            "pulse-rejoin-sync-extra",
            "",
        ] {
            assert!(!should_retry_get_tips_on_remote_sync_subscription_v1(
                "pulse-rejoin",
                unrelated_topic,
                true,
                false,
            ));
        }
    }
}

#[cfg(test)]
mod direct_getblock_no_legacy_broadcast_regressions {
    use super::*;

    #[test]
    fn direct_mode_rejects_legacy_broadcast_before_queuing() {
        assert!(enforce_getblock_legacy_broadcast_policy(false).is_ok());
        assert!(matches!(
            enforce_getblock_legacy_broadcast_policy(true),
            Err(PulseError::Internal(_))
        ));
    }

    #[test]
    fn deployed_getblock_mode_remains_off() {
        assert!(!std::hint::black_box(DIRECT_GETBLOCK_LIVE_REQUESTS_ENABLED));
        assert!(
            enforce_getblock_legacy_broadcast_policy(DIRECT_GETBLOCK_LIVE_REQUESTS_ENABLED).is_ok()
        );
    }
}

#[cfg(test)]
mod direct_getblock_no_legacy_gossip_ingress_regressions {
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
}

#[cfg(test)]
mod bounded_authenticated_tip_refresh_regressions {
    use super::*;

    #[test]
    fn sole_bootstrap_failure_timer_never_inherits_outage_or_replaced_peer() {
        let a = identity::Keypair::generate_ed25519().public().to_peer_id();
        let b = identity::Keypair::generate_ed25519().public().to_peer_id();
        let start = std::time::Instant::now();
        let later = start + StdDuration::from_secs(45);
        let mut observation = None;
        observe_sole_bootstrap_sync_failure(&mut observation, None, start);
        assert!(observation.is_none());
        observe_sole_bootstrap_sync_failure(&mut observation, Some(a), later);
        assert_eq!(observation, Some((a, later)));
        observe_sole_bootstrap_sync_failure(
            &mut observation,
            Some(a),
            later + StdDuration::from_secs(1),
        );
        assert_eq!(observation, Some((a, later)));
        observe_sole_bootstrap_sync_failure(
            &mut observation,
            Some(b),
            later + StdDuration::from_secs(2),
        );
        assert_eq!(observation, Some((b, later + StdDuration::from_secs(2))));
        observe_sole_bootstrap_sync_failure(&mut observation, None, later);
        assert!(observation.is_none());
        observe_sole_bootstrap_sync_failure(&mut observation, Some(a), later);
        assert_eq!(observation, Some((a, later)));
    }

    #[test]
    fn sole_bootstrap_subscription_repair_is_bounded_and_preserves_healthy_routes() {
        assert!(!sole_bootstrap_sync_repair_due(29, None, 1, true, false));
        assert!(sole_bootstrap_sync_repair_due(30, None, 1, true, false));
        assert!(!sole_bootstrap_sync_repair_due(
            120,
            Some(119),
            1,
            true,
            false,
        ));
        assert!(sole_bootstrap_sync_repair_due(
            120,
            Some(120),
            1,
            true,
            false,
        ));
        assert!(!sole_bootstrap_sync_repair_due(120, None, 2, true, false));
        assert!(!sole_bootstrap_sync_repair_due(120, None, 0, true, false));
        assert!(!sole_bootstrap_sync_repair_due(120, None, 1, false, false));
        assert!(!sole_bootstrap_sync_repair_due(120, None, 1, true, true));
    }

    #[test]
    fn observed_auth_subscription_still_retries_after_initial_publish_failure() {
        let peer = identity::Keypair::generate_ed25519()
            .public()
            .to_peer_id()
            .to_string();
        let mut observed = HashSet::new();
        let delivered_one_shot = HashSet::<String>::new();
        assert!(!authenticated_periodic_tip_refresh_allowed(
            &observed,
            |_| true
        ));
        observed.insert(peer.clone());
        assert!(
            authenticated_periodic_tip_refresh_allowed(&observed, |p| p == &peer),
            "observed real subscription allows periodic retry despite failed initial publish"
        );
        assert!(!delivered_one_shot.contains(&peer));
        assert!(
            !authenticated_periodic_tip_refresh_allowed(&observed, |_| false),
            "transport disconnect must prevent periodic publish"
        );
        observed.remove(&peer);
        assert!(
            !authenticated_periodic_tip_refresh_allowed(&observed, |_| true),
            "Gossipsub unsubscribe must revoke periodic authorization"
        );
    }

    #[test]
    fn periodic_tip_request_reobserves_same_canonical_tip_without_rewriting_authority() {
        let mut state = InnerState {
            chain_id: "first-native-v3-network".into(),
            ..InnerState::default()
        };
        let original = TipInventoryStatus {
            chain_id: state.chain_id.clone(),
            selected_tip: Some("44".repeat(32)),
            selected_height: Some(32),
            selected_blue_score: Some(33),
            ordered_dag_tip: Some("44".repeat(32)),
            state_root_digest: Some("55".repeat(32)),
            observed_at_unix: 1_800_000_000,
            inventory_generation: 0,
        };
        next_local_tip_inventory(&mut state, original);
        let frozen = state
            .local_tip_inventory
            .clone()
            .expect("local selected tip");
        assert!(
            periodic_authenticated_get_tips_inventory(
                &mut state,
                "first-native-v3-network",
                frozen.observed_at_unix,
            )
            .is_none(),
            "same-second replays are not fresh requests"
        );
        let published = periodic_authenticated_get_tips_inventory(
            &mut state,
            "first-native-v3-network",
            frozen.observed_at_unix + 15,
        )
        .expect("bounded fresh tip request");
        assert_eq!(published.selected_tip, frozen.selected_tip);
        assert_eq!(published.selected_height, frozen.selected_height);
        assert_eq!(published.inventory_generation, frozen.inventory_generation);
        assert_eq!(published.observed_at_unix, frozen.observed_at_unix + 15);
        assert_eq!(
            state
                .local_tip_inventory
                .as_ref()
                .expect("unchanged authority"),
            &frozen,
            "transport freshness must not change canonical tip generation"
        );
        assert!(
            periodic_authenticated_get_tips_inventory(
                &mut InnerState::default(),
                "first-native-v3-network",
                frozen.observed_at_unix + 30,
            )
            .is_none(),
            "missing local tip must not produce fabricated network evidence"
        );
        let mut empty = InnerState {
            chain_id: "first-native-v3-network".into(),
            ..InnerState::default()
        };
        let chain_id = empty.chain_id.clone();
        next_local_tip_inventory(
            &mut empty,
            TipInventoryStatus {
                chain_id,
                observed_at_unix: frozen.observed_at_unix,
                ..TipInventoryStatus::default()
            },
        );
        assert!(
            periodic_authenticated_get_tips_inventory(
                &mut empty,
                "first-native-v3-network",
                frozen.observed_at_unix + 30,
            )
            .is_none(),
            "existing inventory without a selected tip and height must fail closed"
        );
        assert!(!empty.local_tip_inventory_sent_total.contains_key("GetTips"));
    }
}

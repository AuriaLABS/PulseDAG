use std::time::{SystemTime, UNIX_EPOCH};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    convert::Infallible,
    time::Duration,
};

use async_stream::stream;
use axum::{
    extract::{Query, State},
    response::sse::{Event, KeepAlive, Sse},
    Json,
};
use serde::{Deserialize, Serialize};

use crate::api::{ApiResponse, RpcStateLike};
use pulsedag_core::mempool::{MEMPOOL_PRESSURE_HIGH_BPS, MEMPOOL_PRESSURE_SATURATED_BPS};
use pulsedag_core::{
    combined_pressure_tier, mempool_pressure_bps, pressure_tier_from_bps, SyncPhase,
    SyncProgressCounters,
};
use pulsedag_p2p::mode_connected_peers_are_real_network;

#[derive(Debug, serde::Serialize)]
pub struct RuntimeStatusData {
    pub started_at_unix: u64,
    pub uptime_secs: u64,
    pub burn_in_target_days: u64,
    pub burn_in_elapsed_days: u64,
    pub burn_in_remaining_days: u64,
    pub node_runtime_surface_health: String,
    pub runtime_alert_classes: Vec<String>,
    pub incident_primary_surface: String,
    pub incident_summary: String,
    pub incident_indicators: Vec<String>,
    pub incident_snapshot: RuntimeIncidentSnapshot,
    pub remediation_summary: String,
    pub no_go_escalation: bool,
    pub no_go_reasons: Vec<String>,
    pub node_health_slo_bps: u64,
    pub sync_health_slo_bps: u64,
    pub p2p_health_slo_bps: u64,
    pub mempool_health_slo_bps: u64,
    pub mining_health_slo_bps: u64,
    pub runtime_health_slo_bps: u64,
    pub accepted_p2p_blocks: u64,
    pub rejected_p2p_blocks: u64,
    pub duplicate_p2p_blocks: u64,
    pub queued_orphan_blocks: u64,
    pub adopted_orphan_blocks: u64,
    pub accepted_p2p_txs: u64,
    pub rejected_p2p_txs: u64,
    pub duplicate_p2p_txs: u64,
    pub dropped_p2p_txs: u64,
    pub dropped_p2p_txs_duplicate_mempool: u64,
    pub dropped_p2p_txs_duplicate_confirmed: u64,
    pub dropped_p2p_txs_accept_failed: u64,
    pub dropped_p2p_txs_persist_failed: u64,
    pub tx_rebroadcast_attempts: u64,
    pub tx_rebroadcast_success: u64,
    pub tx_rebroadcast_failed: u64,
    pub tx_rebroadcast_skipped_no_p2p: u64,
    pub tx_rebroadcast_skipped_no_peers: u64,
    pub last_tx_rebroadcast_unix: Option<u64>,
    pub last_tx_rebroadcast_error: Option<String>,
    pub tx_inbound_counters_coherent: bool,
    pub tx_inbound_counter_delta: i64,
    pub tx_drop_reason_counters_coherent: bool,
    pub tx_drop_reason_counter_delta: i64,
    pub tx_rebroadcast_outcomes_coherent: bool,
    pub tx_rebroadcast_outcome_counter_delta: i64,
    pub tx_propagation_health: String,
    pub tx_inbound_total: u64,
    pub tx_inbound_accepted_total: u64,
    pub tx_inbound_rejected_total: u64,
    pub tx_inbound_dropped_total: u64,
    pub last_tx_accept_unix: Option<u64>,
    pub last_tx_reject_unix: Option<u64>,
    pub last_tx_drop_unix: Option<u64>,
    pub last_tx_drop_reason: Option<String>,
    pub last_tx_drop_txid: Option<String>,
    pub tx_drop_reasons: Vec<String>,
    pub mempool_transactions: usize,
    pub mempool_max_transactions: usize,
    pub mempool_orphan_transactions: usize,
    pub mempool_max_orphans: usize,
    pub mempool_pending_transactions: usize,
    pub mempool_capacity_remaining_transactions: usize,
    pub mempool_pressure_bps: u64,
    pub mempool_orphan_pressure_bps: u64,
    pub mempool_pressure_tier: String,
    pub mempool_orphan_pressure_tier: String,
    pub mempool_backpressure_active: bool,
    pub mempool_backpressure_signal: String,
    pub mempool_surface_health: String,
    pub mempool_admitted_total: u64,
    pub mempool_rejected_total: u64,
    pub mempool_rejected_low_priority_total: u64,
    pub mempool_evicted_total: u64,
    pub mempool_pressure_events_total: u64,
    pub mempool_reconcile_runs_total: u64,
    pub mempool_reconcile_removed_total: u64,
    pub mempool_orphaned_total: u64,
    pub mempool_orphan_promoted_total: u64,
    pub mempool_orphan_dropped_total: u64,
    pub mempool_orphan_pruned_total: u64,
    pub accepted_mined_blocks: u64,
    pub rejected_mined_blocks: u64,
    pub external_mining_templates_emitted: u64,
    pub external_mining_templates_invalidated: u64,
    pub external_mining_stale_work_detected: u64,
    pub template_selected_parent: Option<String>,
    pub template_parent_count: u64,
    pub template_blue_score: u64,
    pub template_merge_set_size: u64,
    pub template_stale_reject_total: u64,
    pub duplicate_tx_filtered_total: u64,
    pub external_mining_submit_accepted: u64,
    pub external_mining_submit_rejected: u64,
    pub external_mining_rejected_invalid_pow: u64,
    pub external_mining_rejected_stale_template: u64,
    pub external_mining_rejected_unknown_template: u64,
    pub external_mining_rejected_submit_block_error: u64,
    pub external_mining_rejected_duplicate_block: u64,
    pub external_mining_rejected_invalid_block: u64,
    pub external_mining_rejected_chain_id_mismatch: u64,
    pub external_mining_rejected_internal_error: u64,
    pub external_mining_rejected_storage_error: u64,
    pub external_mining_last_template_id: Option<String>,
    pub external_mining_last_rejection_kind: Option<String>,
    pub external_mining_last_rejection_reason: Option<String>,
    pub external_mining_last_invalid_pow_reason: Option<String>,
    pub external_mining_submit_inflight: u64,
    pub external_mining_submit_started_total: u64,
    pub external_mining_submit_completed_total: u64,
    pub external_mining_submit_timeout_total: u64,
    pub external_mining_submit_actor_queue_len: u64,
    pub external_mining_submit_actor_queue_full_total: u64,
    pub external_mining_submit_actor_timeout_total: u64,
    pub external_mining_submit_actor_completed_total: u64,
    pub external_mining_submit_actor_oldest_pending_age_ms: u64,
    pub external_mining_last_submit_phase: Option<String>,
    pub external_mining_last_submit_duration_ms: u64,
    pub external_mining_max_submit_duration_ms: u64,
    pub external_mining_submit_lock_wait_ms: u64,
    pub external_mining_submit_accept_ms: u64,
    pub external_mining_submit_post_accept_ms: u64,
    pub external_mining_submit_total: u64,
    pub pulsedag_blocks_accepted_total: u64,
    pub pulsedag_blocks_rejected_total: u64,
    pub pulsedag_invalid_pow_total: u64,
    pub pulsedag_mining_templates_total: u64,
    pub pulsedag_mining_submits_total: u64,
    pub pulsedag_p2p_blocks_received_total: u64,
    pub pulsedag_sync_missing_parents_total: u64,
    pub external_mining_submit_outcome_total: u64,
    pub external_mining_submit_outcome_counters_coherent: bool,
    pub external_mining_submit_outcome_counter_delta: i64,
    pub external_mining_rejection_reason_total: u64,
    pub external_mining_rejection_counters_coherent: bool,
    pub external_mining_rejection_counter_delta: i64,
    pub external_mining_stale_work_submit_rejections: u64,
    pub external_mining_stale_work_template_invalidations: u64,
    pub external_mining_template_health: String,
    pub external_mining_template_stale_submit_ratio_bps: u64,
    pub external_mining_hashrate_hps: u64,
    pub external_mining_worker_efficiency_bps: u64,
    pub external_mining_stale_efficiency_bps: u64,
    pub external_mining_template_usefulness_bps: u64,
    pub external_mining_template_rollup: String,
    pub external_mining_surface_health: String,
    pub startup_snapshot_exists: bool,
    pub startup_persisted_block_count: usize,
    pub startup_persisted_max_height: u64,
    pub startup_consistency_issue_count: usize,
    pub startup_recovery_mode: String,
    pub startup_rebuild_reason: Option<String>,
    pub startup_path: String,
    pub startup_bootstrap_mode: String,
    pub startup_status_summary: String,
    pub startup_fastboot_used: bool,
    pub startup_snapshot_detected: bool,
    pub startup_snapshot_validated: bool,
    pub startup_delta_applied: bool,
    pub startup_replay_required: bool,
    pub startup_fallback_reason: Option<String>,
    pub startup_duration_ms: u128,
    pub last_self_audit_unix: Option<u64>,
    pub last_self_audit_ok: bool,
    pub last_self_audit_issue_count: usize,
    pub last_self_audit_message: Option<String>,
    pub recovery_confidence: String,
    pub recovery_confidence_reason: String,
    pub recovery_confidence_non_misleading: bool,
    pub last_observed_best_height: u64,
    pub last_height_change_unix: Option<u64>,
    pub active_alerts: Vec<String>,
    pub snapshot_auto_every_blocks: u64,
    pub auto_prune_enabled: bool,
    pub auto_prune_every_blocks: u64,
    pub prune_keep_recent_blocks: u64,
    pub prune_require_snapshot: bool,
    pub last_snapshot_height: Option<u64>,
    pub last_snapshot_unix: Option<u64>,
    pub last_prune_height: Option<u64>,
    pub last_prune_unix: Option<u64>,
    pub sync_phase: SyncPhase,
    pub sync_surface_health: String,
    pub sync_counters_coherent: bool,
    pub sync_last_transition_unix: Option<u64>,
    pub sync_completed_cycles: u64,
    pub sync_restart_count: u64,
    pub sync_last_error: Option<String>,
    pub sync_selected_peer: Option<String>,
    pub sync_selection_version: u64,
    pub sync_fallback_count: u64,
    pub sync_timeout_fallback_count: u64,
    pub sync_last_fallback_reason: Option<String>,
    pub sync_last_fallback_peer: Option<String>,
    pub sync_counters: SyncProgressCounters,
    pub sync_blocks_request_backlog: u64,
    pub sync_blocks_validation_backlog: u64,
    pub sync_catchup_stage: String,
    pub sync_lag_blocks: u64,
    pub sync_lag_band: String,
    pub sync_catchup_progress_bps: u64,
    pub sync_catchup_summary: String,
    pub sync_recovery_reason: Option<String>,
    pub target_block_interval_secs: u64,
    pub window_size: usize,
    pub retarget_multiplier_bps: u64,
    pub retarget_min_bps: u64,
    pub retarget_max_bps: u64,
    pub retarget_was_clamped: bool,
    pub retarget_rationale: String,
    pub retarget_signal_quality: String,
    pub suggested_difficulty: u64,
    pub p2p_peer_reconnect_attempts: u64,
    pub p2p_peer_recovery_success_count: u64,
    pub p2p_last_peer_recovery_unix: Option<u64>,
    pub p2p_peer_cooldown_suppressed_count: u64,
    pub p2p_peer_flap_suppressed_count: u64,
    pub p2p_peer_message_rate_limited_count: u64,
    pub p2p_peer_effective_count: usize,
    pub p2p_peer_min_target_missed_total: u64,
    pub p2p_peer_cooldown_bypassed_for_connectivity_total: u64,
    pub p2p_peer_rate_limit_recovery_suppressed_total: u64,
    pub p2p_peer_rate_limit_by_kind_total: BTreeMap<String, u64>,
    pub p2p_peer_suppressed_dial_count: u64,
    pub p2p_peers_under_cooldown: usize,
    pub p2p_peers_under_flap_guard: usize,
    pub p2p_peer_lifecycle_watch: usize,
    pub p2p_peer_lifecycle_cooldown: usize,
    pub p2p_degraded_mode: String,
    pub p2p_connection_shaping_active: bool,
    pub p2p_last_peer_seen_unix: Option<u64>,
    pub p2p_peers_with_recent_failures: usize,
    pub p2p_connected_peers_are_real_network: bool,
    pub p2p_peer_health_healthy: usize,
    pub p2p_peer_health_degraded: usize,
    pub p2p_peer_health_recovering: usize,
    pub p2p_peer_health_total: usize,
    pub p2p_peer_health_counters_coherent: bool,
    pub p2p_surface_health: String,
    pub p2p_tx_outbound_duplicates_suppressed: usize,
    pub p2p_tx_outbound_first_seen_relayed: usize,
    pub p2p_tx_outbound_recovery_relayed: usize,
    pub p2p_tx_outbound_priority_relayed: usize,
    pub p2p_tx_outbound_budget_suppressed: usize,
    pub p2p_tx_relay_total_events: usize,
    pub p2p_tx_relay_duplicate_ratio_bps: u64,
    pub p2p_tx_relay_budget_suppression_ratio_bps: u64,
    pub p2p_block_outbound_duplicates_suppressed: usize,
    pub p2p_block_outbound_first_seen_relayed: usize,
    pub p2p_block_outbound_recovery_relayed: usize,
    pub p2p_block_relay_total_events: usize,
    pub p2p_block_relay_duplicate_ratio_bps: u64,
    pub p2p_inbound_duplicates_suppressed: usize,
    pub p2p_tx_inbound_received: usize,
    pub p2p_tx_inbound_accepted: usize,
    pub p2p_tx_inbound_duplicate: usize,
    pub p2p_tx_inbound_invalid: usize,
    pub p2p_tx_relayed: usize,
    pub p2p_tx_relay_suppressed_budget: usize,
    pub p2p_tx_relay_suppressed_duplicate: usize,
    pub p2p_queued_block_messages: usize,
    pub p2p_queued_non_block_messages: usize,
    pub p2p_queue_max_depth: usize,
    pub p2p_dequeued_block_messages: usize,
    pub p2p_dequeued_non_block_messages: usize,
    pub p2p_queue_block_priority_picks: usize,
    pub p2p_queue_non_block_fair_picks: usize,
    pub p2p_queue_starvation_relief_picks: usize,
    pub p2p_queue_backpressure_drops: usize,
    pub p2p_enabled: bool,
    pub p2p_mode: String,
    pub p2p_peer_count: usize,
    pub p2p_listening_addresses: Vec<String>,
    pub p2p_topics: Vec<String>,
    pub pending_block_requests: usize,
    pub pending_missing_parents: usize,
    pub sync_state: String,
    pub selected_sync_peer: Option<String>,
    pub last_accepted_peer_block: Option<String>,
    pub last_rejected_peer_block_reason: Option<String>,
    pub p2p_ready_for_private_rehearsal: bool,
    pub readiness_reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeIncidentSnapshot {
    pub primary_surface: String,
    pub status: String,
    pub summary: String,
    pub indicators: Vec<String>,
    pub remediation_summary: String,
    pub no_go_escalation: bool,
    pub no_go_reasons: Vec<String>,
    pub alert_class_count: usize,
    pub runtime_health_slo_bps: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeTrendWindow {
    pub label: String,
    pub span_secs: u64,
    pub event_count: usize,
    pub warn_or_error_count: usize,
    pub dominant_kind: Option<String>,
    pub incident_snapshot: RuntimeIncidentSnapshot,
}

#[derive(Debug, Clone)]
struct SyncCatchupView {
    stage: String,
    lag_blocks: u64,
    lag_band: String,
    progress_bps: u64,
    summary: String,
    recovery_reason: Option<String>,
}

fn lag_band(lag_blocks: u64) -> &'static str {
    match lag_blocks {
        0 => "aligned",
        1..=2 => "near_tip",
        3..=10 => "catching_up",
        11..=100 => "lagging",
        _ => "severely_lagging",
    }
}

fn sync_catchup_view(runtime: &crate::api::NodeRuntimeStats, now_unix: u64) -> SyncCatchupView {
    let request_backlog = runtime
        .sync_pipeline
        .counters
        .blocks_requested
        .saturating_sub(runtime.sync_pipeline.counters.blocks_acquired);
    let validation_backlog = runtime
        .sync_pipeline
        .counters
        .blocks_acquired
        .saturating_sub(runtime.sync_pipeline.counters.blocks_applied);
    let lag_blocks = request_backlog.max(validation_backlog);
    let lag_band = lag_band(lag_blocks).to_string();
    let progress_bps = if runtime.sync_pipeline.counters.blocks_requested == 0 {
        if lag_blocks == 0 {
            10_000
        } else {
            0
        }
    } else {
        runtime
            .sync_pipeline
            .counters
            .blocks_applied
            .saturating_mul(10_000)
            .saturating_div(runtime.sync_pipeline.counters.blocks_requested)
            .min(10_000)
    };
    let sync_counters_coherent = runtime.sync_pipeline.counters.blocks_applied
        <= runtime.sync_pipeline.counters.blocks_validated
        && runtime.sync_pipeline.counters.blocks_validated
            <= runtime.sync_pipeline.counters.blocks_acquired
        && runtime.sync_pipeline.counters.blocks_acquired
            <= runtime.sync_pipeline.counters.blocks_requested;
    let stalled = runtime.sync_pipeline.phase != SyncPhase::Idle
        && lag_blocks > 0
        && runtime
            .sync_pipeline
            .last_transition_unix
            .map(|ts| now_unix.saturating_sub(ts) > 120)
            .unwrap_or(false);
    let stage = if runtime.sync_pipeline.last_error.is_some() || !sync_counters_coherent {
        "degraded"
    } else if stalled {
        "stalled"
    } else {
        match runtime.sync_pipeline.phase {
            SyncPhase::Idle if lag_blocks == 0 => "steady",
            SyncPhase::Idle => "recovering",
            SyncPhase::PeerSelection => "discovering",
            SyncPhase::HeaderDiscovery => "discovering",
            SyncPhase::BlockAcquisition => "acquiring",
            SyncPhase::ValidationApplication => "validating",
            SyncPhase::CatchUpCompletion => "steady",
        }
    }
    .to_string();
    let recovery_reason = if let Some(err) = runtime.sync_pipeline.last_error.clone() {
        Some(format!("sync error: {err}"))
    } else if !sync_counters_coherent {
        Some("sync counter incoherence detected; verify sync pipeline accounting".to_string())
    } else if stalled {
        Some(format!(
            "no-progress escalation: sync stalled in {:?} with lag_band={lag_band}; bounded remediation active (fallbacks={}, timeouts={}, restarts={})",
            runtime.sync_pipeline.phase,
            runtime.sync_pipeline.fallback_count,
            runtime.sync_pipeline.timeout_fallback_count,
            runtime.sync_pipeline.restart_count
        ))
    } else if lag_blocks > 0 {
        Some(format!(
            "catch-up in progress: stage={stage}, lag_band={lag_band}, request_backlog={request_backlog}, validation_backlog={validation_backlog}"
        ))
    } else {
        None
    };
    let summary = format!(
        "stage={stage} lag_blocks={lag_blocks} lag_band={lag_band} progress_bps={progress_bps} request_backlog={request_backlog} validation_backlog={validation_backlog}"
    );
    SyncCatchupView {
        stage,
        lag_blocks,
        lag_band,
        progress_bps,
        summary,
        recovery_reason,
    }
}

#[derive(Default)]
struct RuntimeP2pRecoverySummary {
    enabled: bool,
    mode: String,
    peer_count: usize,
    listening_addresses: Vec<String>,
    topics: Vec<String>,
    selected_sync_peer: Option<String>,
    reconnect_attempts: u64,
    recovery_success_count: u64,
    last_recovery_unix: Option<u64>,
    cooldown_suppressed_count: u64,
    flap_suppressed_count: u64,
    message_rate_limited_count: u64,
    suppressed_dial_count: u64,
    peers_under_cooldown: usize,
    peers_under_flap_guard: usize,
    peer_lifecycle_watch: usize,
    peer_lifecycle_cooldown: usize,
    degraded_mode: String,
    connection_shaping_active: bool,
    last_peer_seen_unix: Option<u64>,
    peers_with_recent_failures: usize,
    connected_peers_are_real_network: bool,
    peer_health_healthy: usize,
    peer_health_degraded: usize,
    peer_health_recovering: usize,
    tx_outbound_duplicates_suppressed: usize,
    tx_outbound_first_seen_relayed: usize,
    tx_outbound_recovery_relayed: usize,
    tx_outbound_priority_relayed: usize,
    tx_outbound_budget_suppressed: usize,
    block_outbound_duplicates_suppressed: usize,
    block_outbound_first_seen_relayed: usize,
    block_outbound_recovery_relayed: usize,
    inbound_duplicates_suppressed: usize,
    tx_inbound_received: usize,
    tx_inbound_accepted: usize,
    tx_inbound_duplicate: usize,
    tx_inbound_invalid: usize,
    tx_relayed: usize,
    tx_relay_suppressed_budget: usize,
    tx_relay_suppressed_duplicate: usize,
    queued_block_messages: usize,
    queued_non_block_messages: usize,
    queue_max_depth: usize,
    dequeued_block_messages: usize,
    dequeued_non_block_messages: usize,
    queue_block_priority_picks: usize,
    queue_non_block_fair_picks: usize,
    queue_starvation_relief_picks: usize,
    queue_backpressure_drops: usize,
}

#[derive(Debug, Clone)]
struct StartupStatusView {
    path: String,
    bootstrap_mode: String,
    status_summary: String,
    fastboot_used: bool,
    snapshot_detected: bool,
    snapshot_validated: bool,
    delta_applied: bool,
    replay_required: bool,
    fallback_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeSurfaceRollup {
    pub startup_path: String,
    pub startup_bootstrap_mode: String,
    pub startup_status_summary: String,
    pub startup_fastboot_used: bool,
    pub startup_snapshot_detected: bool,
    pub startup_snapshot_validated: bool,
    pub startup_delta_applied: bool,
    pub startup_replay_required: bool,
    pub startup_fallback_reason: Option<String>,
    pub sync_surface_health: String,
    pub sync_counters_coherent: bool,
    pub tx_propagation_health: String,
    pub tx_inbound_counters_coherent: bool,
    pub tx_drop_reason_counters_coherent: bool,
    pub tx_rebroadcast_outcomes_coherent: bool,
    pub external_mining_surface_health: String,
    pub external_mining_template_health: String,
    pub external_mining_submit_outcome_counters_coherent: bool,
    pub external_mining_rejection_counters_coherent: bool,
    pub node_runtime_surface_health: String,
    pub runtime_alert_classes: Vec<String>,
    pub incident_primary_surface: String,
    pub incident_summary: String,
    pub incident_indicators: Vec<String>,
    pub remediation_summary: String,
    pub no_go_escalation: bool,
    pub no_go_reasons: Vec<String>,
    pub node_health_slo_bps: u64,
    pub sync_health_slo_bps: u64,
    pub p2p_health_slo_bps: u64,
    pub mempool_health_slo_bps: u64,
    pub mining_health_slo_bps: u64,
    pub runtime_health_slo_bps: u64,
    pub recovery_confidence: String,
    pub recovery_confidence_reason: String,
    pub recovery_confidence_non_misleading: bool,
}

fn degraded_penalty_bps(health: &str, counter_coherent: bool) -> u64 {
    if !counter_coherent || health == "counter_mismatch" {
        10_000
    } else if matches!(
        health,
        "degraded" | "stale_dominant" | "rebroadcast_stalled" | "saturated"
    ) {
        5_000
    } else if matches!(health, "watch" | "elevated" | "high_pressure") {
        2_000
    } else {
        0
    }
}

fn sync_surface_health(runtime: &crate::api::NodeRuntimeStats) -> (String, bool) {
    let sync_counters_coherent = runtime.sync_pipeline.counters.blocks_applied
        <= runtime.sync_pipeline.counters.blocks_validated
        && runtime.sync_pipeline.counters.blocks_validated
            <= runtime.sync_pipeline.counters.blocks_acquired
        && runtime.sync_pipeline.counters.blocks_acquired
            <= runtime.sync_pipeline.counters.blocks_requested;
    let sync_surface_health =
        if !sync_counters_coherent || runtime.sync_pipeline.last_error.is_some() {
            "degraded"
        } else if runtime.sync_pipeline.phase == SyncPhase::Idle {
            "idle"
        } else {
            "active"
        };
    (sync_surface_health.to_string(), sync_counters_coherent)
}

pub(crate) fn runtime_surface_rollup(
    runtime: &crate::api::NodeRuntimeStats,
) -> RuntimeSurfaceRollup {
    let startup = startup_status_view(runtime);
    let tx_inbound_outcome_total = runtime
        .tx_inbound_accepted_total
        .saturating_add(runtime.tx_inbound_dropped_total);
    let tx_inbound_counter_delta = i64::try_from(runtime.tx_inbound_total).unwrap_or(i64::MAX)
        - i64::try_from(tx_inbound_outcome_total).unwrap_or(i64::MAX);
    let tx_drop_reason_total = runtime
        .dropped_p2p_txs_duplicate_mempool
        .saturating_add(runtime.dropped_p2p_txs_duplicate_confirmed)
        .saturating_add(runtime.dropped_p2p_txs_accept_failed)
        .saturating_add(runtime.dropped_p2p_txs_persist_failed);
    let tx_drop_reason_counter_delta = i64::try_from(runtime.dropped_p2p_txs).unwrap_or(i64::MAX)
        - i64::try_from(tx_drop_reason_total).unwrap_or(i64::MAX);
    let tx_rebroadcast_outcome_total = runtime
        .tx_rebroadcast_success
        .saturating_add(runtime.tx_rebroadcast_failed);
    let tx_rebroadcast_outcome_counter_delta = i64::try_from(runtime.tx_rebroadcast_attempts)
        .unwrap_or(i64::MAX)
        - i64::try_from(tx_rebroadcast_outcome_total).unwrap_or(i64::MAX);
    let tx_propagation_health = if tx_inbound_counter_delta != 0
        || tx_drop_reason_counter_delta != 0
        || tx_rebroadcast_outcome_counter_delta != 0
    {
        "counter_mismatch"
    } else if runtime.tx_rebroadcast_attempts > 0 && runtime.tx_rebroadcast_success == 0 {
        "rebroadcast_stalled"
    } else if runtime.tx_rebroadcast_failed > 0
        || runtime.tx_rebroadcast_skipped_no_p2p > 0
        || runtime.tx_rebroadcast_skipped_no_peers > 0
    {
        "degraded"
    } else {
        "healthy"
    };
    let external_mining_submit_total = runtime
        .external_mining_submit_accepted
        .saturating_add(runtime.external_mining_submit_rejected);
    let external_mining_submit_outcome_total = runtime
        .accepted_mined_blocks
        .saturating_add(runtime.rejected_mined_blocks);
    let external_mining_submit_outcome_counter_delta = i64::try_from(external_mining_submit_total)
        .unwrap_or(i64::MAX)
        - i64::try_from(external_mining_submit_outcome_total).unwrap_or(i64::MAX);
    let external_mining_rejection_reason_total = runtime
        .external_mining_rejected_invalid_pow
        .saturating_add(runtime.external_mining_rejected_stale_template)
        .saturating_add(runtime.external_mining_rejected_unknown_template)
        .saturating_add(runtime.external_mining_rejected_submit_block_error)
        .saturating_add(runtime.external_mining_rejected_duplicate_block)
        .saturating_add(runtime.external_mining_rejected_invalid_block)
        .saturating_add(runtime.external_mining_rejected_chain_id_mismatch)
        .saturating_add(runtime.external_mining_rejected_internal_error)
        .saturating_add(runtime.external_mining_rejected_storage_error);
    let external_mining_rejection_counter_delta =
        i64::try_from(runtime.external_mining_submit_rejected).unwrap_or(i64::MAX)
            - i64::try_from(external_mining_rejection_reason_total).unwrap_or(i64::MAX);
    let external_mining_surface_health = if external_mining_submit_outcome_counter_delta != 0
        || external_mining_rejection_counter_delta != 0
    {
        "counter_mismatch"
    } else if runtime.external_mining_submit_rejected > 0 {
        "degraded"
    } else {
        "healthy"
    };
    let external_mining_template_stale_submit_ratio_bps = if external_mining_submit_total == 0 {
        0
    } else {
        runtime
            .external_mining_rejected_stale_template
            .saturating_mul(10_000)
            .saturating_div(external_mining_submit_total)
            .min(10_000)
    };
    let external_mining_template_health = if external_mining_submit_outcome_counter_delta != 0
        || external_mining_rejection_counter_delta != 0
    {
        "counter_mismatch"
    } else if external_mining_submit_total == 0 {
        "idle"
    } else if external_mining_template_stale_submit_ratio_bps >= 5_000 {
        "stale_dominant"
    } else if runtime.external_mining_rejected_stale_template > 0 {
        "watch"
    } else {
        "healthy"
    };
    let (sync_surface_health, sync_counters_coherent) = sync_surface_health(runtime);
    let mempool_surface_health = if runtime.active_alerts.iter().any(|alert| {
        alert.contains("[mempool_pressure]")
            || alert.contains("high mempool size")
            || alert.contains("high orphan count")
    }) {
        "elevated"
    } else {
        "normal"
    };
    let p2p_surface_health = if runtime
        .active_alerts
        .iter()
        .any(|alert| alert.contains("peer") || alert.contains("p2p"))
    {
        "degraded"
    } else {
        "healthy"
    };
    let node_runtime_surface_health = if !runtime.active_alerts.is_empty()
        || !runtime.last_self_audit_ok
        || runtime.last_self_audit_issue_count > 0
        || runtime.startup_consistency_issue_count > 0
        || sync_surface_health == "degraded"
        || external_mining_surface_health == "counter_mismatch"
        || tx_propagation_health == "counter_mismatch"
    {
        "degraded"
    } else {
        "healthy"
    };
    let mut runtime_alert_classes = BTreeMap::new();
    if !runtime.last_self_audit_ok
        || runtime.last_self_audit_issue_count > 0
        || runtime.startup_consistency_issue_count > 0
    {
        runtime_alert_classes.insert("node_integrity".to_string(), 1usize);
    }
    if sync_surface_health == "degraded" {
        runtime_alert_classes.insert("sync_pipeline".to_string(), 1usize);
    }
    if tx_propagation_health != "healthy" {
        runtime_alert_classes.insert("tx_propagation".to_string(), 1usize);
    }
    if mempool_surface_health != "normal" {
        runtime_alert_classes.insert("mempool_pressure".to_string(), 1usize);
    }
    if p2p_surface_health != "healthy" {
        runtime_alert_classes.insert("p2p_recovery".to_string(), 1usize);
    }
    if external_mining_surface_health != "healthy" || external_mining_template_health != "healthy" {
        runtime_alert_classes.insert("mining_submissions".to_string(), 1usize);
    }
    if runtime
        .active_alerts
        .iter()
        .any(|alert| alert.contains("[tip_stagnation]") || alert.contains("stagnant"))
    {
        runtime_alert_classes.insert("tip_stagnation".to_string(), 1usize);
    }
    let runtime_alert_classes: Vec<String> = runtime_alert_classes.into_keys().collect();
    let node_health_slo_bps = 10_000u64.saturating_sub(degraded_penalty_bps(
        node_runtime_surface_health,
        runtime.last_self_audit_ok && runtime.last_self_audit_issue_count == 0,
    ));
    let sync_health_slo_bps = 10_000u64.saturating_sub(degraded_penalty_bps(
        &sync_surface_health,
        sync_counters_coherent,
    ));
    let p2p_health_slo_bps = 10_000u64.saturating_sub(degraded_penalty_bps(
        p2p_surface_health,
        p2p_surface_health != "counter_mismatch",
    ));
    let mempool_health_slo_bps =
        10_000u64.saturating_sub(degraded_penalty_bps(mempool_surface_health, true));
    let mining_health_slo_bps = 10_000u64.saturating_sub(degraded_penalty_bps(
        external_mining_template_health,
        external_mining_submit_outcome_counter_delta == 0
            && external_mining_rejection_counter_delta == 0,
    ));
    let runtime_health_slo_bps = (node_health_slo_bps
        .saturating_add(sync_health_slo_bps)
        .saturating_add(p2p_health_slo_bps)
        .saturating_add(mempool_health_slo_bps)
        .saturating_add(mining_health_slo_bps))
        / 5;
    let incident_primary_surface = runtime_alert_classes
        .first()
        .cloned()
        .unwrap_or_else(|| "none".to_string());
    let mut incident_indicators = Vec::new();
    if !runtime.active_alerts.is_empty() {
        incident_indicators.push(format!(
            "active_alerts={}",
            runtime.active_alerts.join(" | ")
        ));
    }
    if sync_surface_health == "degraded" {
        incident_indicators.push(format!(
            "sync_degraded last_error={}",
            runtime
                .sync_pipeline
                .last_error
                .clone()
                .unwrap_or_else(|| "none".to_string())
        ));
    }
    if tx_propagation_health != "healthy" {
        incident_indicators.push(format!("tx_propagation={tx_propagation_health}"));
    }
    if external_mining_surface_health != "healthy" {
        incident_indicators.push(format!(
            "mining_surface={} template={}",
            external_mining_surface_health, external_mining_template_health
        ));
    }
    if incident_indicators.is_empty() {
        incident_indicators.push("no incident indicators".to_string());
    }
    let mut remediation_hints = Vec::new();
    if sync_surface_health == "degraded" {
        remediation_hints.push(format!(
            "sync remediation: inspect /sync/status and bounded counters fallback_count={} timeout_fallback_count={} restart_count={}",
            runtime.sync_pipeline.fallback_count,
            runtime.sync_pipeline.timeout_fallback_count,
            runtime.sync_pipeline.restart_count
        ));
    }
    if tx_propagation_health != "healthy" {
        remediation_hints.push(format!(
            "relay remediation: verify inbound/rebroadcast counter coherence (inbound_delta={} drop_delta={} rebroadcast_delta={})",
            tx_inbound_counter_delta,
            tx_drop_reason_counter_delta,
            tx_rebroadcast_outcome_counter_delta
        ));
    }
    if external_mining_surface_health != "healthy" || external_mining_template_health != "healthy" {
        remediation_hints.push(format!(
            "mining remediation: audit template/submit counters (submit_outcome_delta={} rejection_delta={} stale_ratio_bps={})",
            external_mining_submit_outcome_counter_delta,
            external_mining_rejection_counter_delta,
            external_mining_template_stale_submit_ratio_bps
        ));
    }
    if !runtime.last_self_audit_ok
        || runtime.last_self_audit_issue_count > 0
        || runtime.startup_consistency_issue_count > 0
    {
        remediation_hints.push("node remediation: run maintenance self-check and startup integrity runbooks before restart loops".to_string());
    }
    if remediation_hints.is_empty() {
        remediation_hints
            .push("no remediation required: runtime surfaces are coherent".to_string());
    }
    let remediation_summary = remediation_hints.join(" | ");
    let mut no_go_reasons = Vec::new();
    if !runtime.last_self_audit_ok
        || runtime.last_self_audit_issue_count > 0
        || runtime.startup_consistency_issue_count > 0
    {
        no_go_reasons.push("node_integrity_unresolved".to_string());
    }
    if !sync_counters_coherent || runtime.sync_pipeline.last_error.is_some() {
        no_go_reasons.push("sync_pipeline_incoherent_or_error".to_string());
    }
    if tx_inbound_counter_delta != 0
        || tx_drop_reason_counter_delta != 0
        || tx_rebroadcast_outcome_counter_delta != 0
    {
        no_go_reasons.push("tx_propagation_counter_mismatch".to_string());
    }
    if external_mining_submit_outcome_counter_delta != 0
        || external_mining_rejection_counter_delta != 0
    {
        no_go_reasons.push("mining_counter_mismatch".to_string());
    }
    let no_go_escalation = !no_go_reasons.is_empty();
    let incident_summary = format!(
        "primary_surface={} classes={} runtime_health_slo_bps={}",
        incident_primary_surface,
        runtime_alert_classes.len(),
        runtime_health_slo_bps
    );
    let recovery_confidence_non_misleading = !runtime.startup_replay_required
        || runtime.startup_fallback_reason.is_some()
        || runtime.startup_consistency_issue_count == 0;
    let (recovery_confidence, recovery_confidence_reason) = if !runtime.last_self_audit_ok
        || runtime.last_self_audit_issue_count > 0
        || runtime.startup_consistency_issue_count > 0
    {
        (
            "low".to_string(),
            "self-audit or startup consistency checks report unresolved issues".to_string(),
        )
    } else if runtime.startup_fastboot_used
        && runtime.startup_snapshot_detected
        && runtime.startup_snapshot_validated
    {
        (
            "high".to_string(),
            "startup snapshot validation and self-audit signals are both healthy".to_string(),
        )
    } else {
        (
            "medium".to_string(),
            "runtime is healthy but snapshot-assisted startup evidence is incomplete".to_string(),
        )
    };

    RuntimeSurfaceRollup {
        startup_path: startup.path,
        startup_bootstrap_mode: startup.bootstrap_mode,
        startup_status_summary: startup.status_summary,
        startup_fastboot_used: startup.fastboot_used,
        startup_snapshot_detected: startup.snapshot_detected,
        startup_snapshot_validated: startup.snapshot_validated,
        startup_delta_applied: startup.delta_applied,
        startup_replay_required: startup.replay_required,
        startup_fallback_reason: startup.fallback_reason,
        sync_surface_health,
        sync_counters_coherent,
        tx_propagation_health: tx_propagation_health.to_string(),
        tx_inbound_counters_coherent: tx_inbound_counter_delta == 0,
        tx_drop_reason_counters_coherent: tx_drop_reason_counter_delta == 0,
        tx_rebroadcast_outcomes_coherent: tx_rebroadcast_outcome_counter_delta == 0,
        external_mining_surface_health: external_mining_surface_health.to_string(),
        external_mining_template_health: external_mining_template_health.to_string(),
        external_mining_submit_outcome_counters_coherent:
            external_mining_submit_outcome_counter_delta == 0,
        external_mining_rejection_counters_coherent: external_mining_rejection_counter_delta == 0,
        node_runtime_surface_health: node_runtime_surface_health.to_string(),
        runtime_alert_classes,
        incident_primary_surface,
        incident_summary,
        incident_indicators,
        remediation_summary,
        no_go_escalation,
        no_go_reasons,
        node_health_slo_bps,
        sync_health_slo_bps,
        p2p_health_slo_bps,
        mempool_health_slo_bps,
        mining_health_slo_bps,
        runtime_health_slo_bps,
        recovery_confidence,
        recovery_confidence_reason,
        recovery_confidence_non_misleading,
    }
}

pub(crate) fn runtime_incident_snapshot(
    rollup: &RuntimeSurfaceRollup,
    warn_or_error_count: usize,
    event_count: usize,
) -> RuntimeIncidentSnapshot {
    let status = if rollup.node_runtime_surface_health == "degraded" || warn_or_error_count > 0 {
        "active"
    } else if event_count > 0 {
        "monitoring"
    } else {
        "quiet"
    };
    let mut indicators = rollup.incident_indicators.clone();
    indicators.truncate(5);
    RuntimeIncidentSnapshot {
        primary_surface: rollup.incident_primary_surface.clone(),
        status: status.to_string(),
        summary: format!(
            "{} status={} events={} warn_or_error={} runtime_health_slo_bps={}",
            rollup.incident_summary,
            status,
            event_count,
            warn_or_error_count,
            rollup.runtime_health_slo_bps
        ),
        indicators,
        remediation_summary: rollup.remediation_summary.clone(),
        no_go_escalation: rollup.no_go_escalation,
        no_go_reasons: rollup.no_go_reasons.clone(),
        alert_class_count: rollup.runtime_alert_classes.len(),
        runtime_health_slo_bps: rollup.runtime_health_slo_bps,
    }
}

pub(crate) fn build_runtime_trend_windows(
    events: &[pulsedag_storage::RuntimeEvent],
    rollup: &RuntimeSurfaceRollup,
    now_unix: u64,
) -> Vec<RuntimeTrendWindow> {
    let anchor_unix = events
        .iter()
        .map(|event| event.timestamp_unix)
        .max()
        .unwrap_or(now_unix)
        .max(now_unix);
    [
        ("last_5m", 300u64),
        ("last_30m", 1_800u64),
        ("last_2h", 7_200u64),
    ]
    .into_iter()
    .map(|(label, span_secs)| {
        let mut by_kind: BTreeMap<String, usize> = BTreeMap::new();
        let mut warn_or_error_count = 0usize;
        let mut event_count = 0usize;
        for event in events
            .iter()
            .filter(|event| anchor_unix.saturating_sub(event.timestamp_unix) <= span_secs)
        {
            event_count += 1;
            if matches!(event.level.as_str(), "warn" | "error") {
                warn_or_error_count += 1;
            }
            *by_kind.entry(event.kind.clone()).or_insert(0) += 1;
        }
        let dominant_kind = by_kind
            .into_iter()
            .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
            .map(|(kind, _)| kind);
        RuntimeTrendWindow {
            label: label.to_string(),
            span_secs,
            event_count,
            warn_or_error_count,
            dominant_kind,
            incident_snapshot: runtime_incident_snapshot(rollup, warn_or_error_count, event_count),
        }
    })
    .collect()
}

fn startup_status_view(runtime: &crate::api::NodeRuntimeStats) -> StartupStatusView {
    let path = runtime.startup_path.clone();
    let bootstrap_mode = match path.as_str() {
        "fast_boot" => "snapshot_assisted".to_string(),
        "fallback_full_replay" => "recovery_fallback".to_string(),
        "full_replay" => "replay".to_string(),
        _ => "normal".to_string(),
    };
    let fastboot_used = path == "fast_boot";
    let snapshot_detected = runtime.startup_snapshot_detected || runtime.startup_snapshot_exists;
    let snapshot_validated = fastboot_used;
    let delta_applied = fastboot_used;
    let replay_required = !fastboot_used;
    let fallback_reason = if path == "fallback_full_replay" {
        runtime.startup_fallback_reason.clone().or_else(|| {
            Some(
                "fallback replay reported without explicit reason; inspect startup logs"
                    .to_string(),
            )
        })
    } else {
        None
    };
    let status_summary = if let Some(reason) = fallback_reason.as_ref() {
        format!(
            "{} startup via {}; fallback_reason={}",
            bootstrap_mode, path, reason
        )
    } else {
        format!("{} startup via {}", bootstrap_mode, path)
    };
    StartupStatusView {
        path,
        bootstrap_mode,
        status_summary,
        fastboot_used,
        snapshot_detected,
        snapshot_validated,
        delta_applied,
        replay_required,
        fallback_reason,
    }
}

pub async fn get_runtime_status<S: RpcStateLike>(
    State(state): State<S>,
) -> Json<ApiResponse<RuntimeStatusData>> {
    let runtime_handle = state.runtime();
    let runtime = runtime_handle.read().await;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(runtime.started_at_unix);
    let uptime_secs = now.saturating_sub(runtime.started_at_unix);
    let burn_in_target_days: u64 = 30;
    let burn_in_elapsed_days = uptime_secs / 86_400;
    let burn_in_remaining_days = burn_in_target_days.saturating_sub(burn_in_elapsed_days);
    let chain_handle = state.chain();
    let chain = chain_handle.read().await;
    let rollup = runtime_surface_rollup(&runtime);
    let snapshot = pulsedag_core::dev_difficulty_snapshot(&chain);
    let mempool_transactions = chain.mempool.transactions.len();
    let mempool_max_transactions = chain.mempool.max_transactions;
    let mempool_orphan_transactions = chain.mempool.orphan_transactions.len();
    let mempool_max_orphans = chain.mempool.max_orphans;
    let mempool_pending_transactions =
        mempool_transactions.saturating_add(mempool_orphan_transactions);
    let mempool_capacity_remaining_transactions =
        mempool_max_transactions.saturating_sub(mempool_transactions);
    let mempool_pressure_bps_value =
        mempool_pressure_bps(mempool_transactions, mempool_max_transactions);
    let mempool_orphan_pressure_bps_value =
        mempool_pressure_bps(mempool_orphan_transactions, mempool_max_orphans);
    let mempool_pressure_tier = pressure_tier_from_bps(mempool_pressure_bps_value);
    let mempool_orphan_pressure_tier = pressure_tier_from_bps(mempool_orphan_pressure_bps_value);
    let mempool_combined_pressure_tier = combined_pressure_tier(
        mempool_pressure_bps_value,
        mempool_orphan_pressure_bps_value,
    );
    let mempool_backpressure_active = mempool_pressure_bps_value >= MEMPOOL_PRESSURE_HIGH_BPS
        || mempool_orphan_pressure_bps_value >= MEMPOOL_PRESSURE_HIGH_BPS
        || mempool_capacity_remaining_transactions == 0;
    let mempool_backpressure_signal = if mempool_capacity_remaining_transactions == 0 {
        "at_capacity"
    } else if mempool_orphan_pressure_bps_value >= MEMPOOL_PRESSURE_SATURATED_BPS {
        "orphan_saturated"
    } else if mempool_pressure_bps_value >= MEMPOOL_PRESSURE_SATURATED_BPS {
        "mempool_saturated"
    } else if mempool_orphan_pressure_bps_value >= MEMPOOL_PRESSURE_HIGH_BPS {
        "orphan_high_pressure"
    } else if mempool_pressure_bps_value >= MEMPOOL_PRESSURE_HIGH_BPS {
        "mempool_high_pressure"
    } else {
        "none"
    };
    let p2p_recovery = state
        .p2p()
        .and_then(|p2p| p2p.status().ok())
        .map(|status| {
            let p2p_last_peer_seen_unix = status
                .peer_recovery
                .iter()
                .filter_map(|peer| peer.last_seen_unix)
                .max();
            let p2p_peers_with_recent_failures = status
                .peer_recovery
                .iter()
                .filter(|peer| !peer.recent_failures_unix.is_empty())
                .count();
            RuntimeP2pRecoverySummary {
                enabled: true,
                mode: status.mode.clone(),
                peer_count: status.connected_peers.len(),
                listening_addresses: status.listening.clone(),
                topics: status.topics.clone(),
                selected_sync_peer: status.selected_sync_peer.clone(),
                reconnect_attempts: status.peer_reconnect_attempts,
                recovery_success_count: status.peer_recovery_success_count,
                last_recovery_unix: status.last_peer_recovery_unix,
                cooldown_suppressed_count: status.peer_cooldown_suppressed_count,
                flap_suppressed_count: status.peer_flap_suppressed_count,
                message_rate_limited_count: status.peer_message_rate_limited_count,
                suppressed_dial_count: status.peer_suppressed_dial_count,
                peers_under_cooldown: status.peers_under_cooldown,
                peers_under_flap_guard: status.peers_under_flap_guard,
                last_peer_seen_unix: p2p_last_peer_seen_unix,
                peers_with_recent_failures: p2p_peers_with_recent_failures,
                connected_peers_are_real_network: mode_connected_peers_are_real_network(
                    &status.mode,
                ),
                peer_health_healthy: status.peer_lifecycle_healthy,
                peer_health_degraded: status.peer_lifecycle_degraded,
                peer_health_recovering: status.peer_lifecycle_recovering,
                peer_lifecycle_watch: status.peer_lifecycle_watch,
                peer_lifecycle_cooldown: status.peer_lifecycle_cooldown,
                degraded_mode: status.degraded_mode,
                connection_shaping_active: status.connection_shaping_active,
                tx_outbound_duplicates_suppressed: status.tx_outbound_duplicates_suppressed,
                tx_outbound_first_seen_relayed: status.tx_outbound_first_seen_relayed,
                tx_outbound_recovery_relayed: status.tx_outbound_recovery_relayed,
                tx_outbound_priority_relayed: status.tx_outbound_priority_relayed,
                tx_outbound_budget_suppressed: status.tx_outbound_budget_suppressed,
                block_outbound_duplicates_suppressed: status.block_outbound_duplicates_suppressed,
                block_outbound_first_seen_relayed: status.block_outbound_first_seen_relayed,
                block_outbound_recovery_relayed: status.block_outbound_recovery_relayed,
                inbound_duplicates_suppressed: status.inbound_duplicates_suppressed,
                tx_inbound_received: status.tx_inbound_received,
                tx_inbound_accepted: status.tx_inbound_accepted,
                tx_inbound_duplicate: status.tx_inbound_duplicate,
                tx_inbound_invalid: status.tx_inbound_invalid,
                tx_relayed: status.tx_relayed,
                tx_relay_suppressed_budget: status.tx_relay_suppressed_budget,
                tx_relay_suppressed_duplicate: status.tx_relay_suppressed_duplicate,
                queued_block_messages: status.queued_block_messages,
                queued_non_block_messages: status.queued_non_block_messages,
                queue_max_depth: status.queue_max_depth,
                dequeued_block_messages: status.dequeued_block_messages,
                dequeued_non_block_messages: status.dequeued_non_block_messages,
                queue_block_priority_picks: status.queue_block_priority_picks,
                queue_non_block_fair_picks: status.queue_non_block_fair_picks,
                queue_starvation_relief_picks: status.queue_starvation_relief_picks,
                queue_backpressure_drops: status.queue_backpressure_drops,
            }
        })
        .unwrap_or_default();
    let external_mining_submit_total = runtime
        .external_mining_submit_accepted
        .saturating_add(runtime.external_mining_submit_rejected);
    let external_mining_submit_outcome_total = runtime
        .accepted_mined_blocks
        .saturating_add(runtime.rejected_mined_blocks);
    let external_mining_submit_outcome_counter_delta = i64::try_from(external_mining_submit_total)
        .unwrap_or(i64::MAX)
        - i64::try_from(external_mining_submit_outcome_total).unwrap_or(i64::MAX);
    let external_mining_rejection_reason_total = runtime
        .external_mining_rejected_invalid_pow
        .saturating_add(runtime.external_mining_rejected_stale_template)
        .saturating_add(runtime.external_mining_rejected_unknown_template)
        .saturating_add(runtime.external_mining_rejected_submit_block_error)
        .saturating_add(runtime.external_mining_rejected_duplicate_block)
        .saturating_add(runtime.external_mining_rejected_invalid_block)
        .saturating_add(runtime.external_mining_rejected_chain_id_mismatch)
        .saturating_add(runtime.external_mining_rejected_internal_error)
        .saturating_add(runtime.external_mining_rejected_storage_error);
    let external_mining_rejection_counter_delta =
        i64::try_from(runtime.external_mining_submit_rejected).unwrap_or(i64::MAX)
            - i64::try_from(external_mining_rejection_reason_total).unwrap_or(i64::MAX);
    let external_mining_stale_work_submit_rejections =
        runtime.external_mining_rejected_stale_template;
    let external_mining_stale_work_template_invalidations = runtime
        .external_mining_stale_work_detected
        .saturating_sub(external_mining_stale_work_submit_rejections);
    let external_mining_template_stale_submit_ratio_bps = if external_mining_submit_total == 0 {
        0
    } else {
        external_mining_stale_work_submit_rejections
            .saturating_mul(10_000)
            .saturating_div(external_mining_submit_total)
            .min(10_000)
    };
    let external_mining_template_health = if external_mining_submit_outcome_counter_delta != 0
        || external_mining_rejection_counter_delta != 0
    {
        "counter_mismatch"
    } else if external_mining_submit_total == 0 {
        "idle"
    } else if external_mining_template_stale_submit_ratio_bps >= 5_000 {
        "stale_dominant"
    } else if external_mining_stale_work_submit_rejections > 0 {
        "watch"
    } else {
        "healthy"
    };
    let external_mining_hashrate_hps = if uptime_secs == 0 {
        0
    } else {
        runtime.accepted_mined_blocks.saturating_div(uptime_secs)
    };
    let external_mining_worker_efficiency_bps = if external_mining_submit_total == 0 {
        0
    } else {
        runtime
            .external_mining_submit_accepted
            .saturating_mul(10_000)
            .saturating_div(external_mining_submit_total)
            .min(10_000)
    };
    let external_mining_stale_efficiency_bps = if runtime.external_mining_stale_work_detected == 0 {
        10_000
    } else {
        external_mining_stale_work_template_invalidations
            .saturating_mul(10_000)
            .saturating_div(runtime.external_mining_stale_work_detected)
            .min(10_000)
    };
    let external_mining_template_usefulness_bps = if runtime.external_mining_templates_emitted == 0
    {
        0
    } else {
        runtime
            .external_mining_submit_accepted
            .saturating_mul(10_000)
            .saturating_div(runtime.external_mining_templates_emitted)
            .min(10_000)
    };
    let external_mining_template_rollup = format!(
        "template_health={} stale_submit_rejections={} stale_template_invalidations={} stale_submit_ratio_bps={} worker_efficiency_bps={} stale_efficiency_bps={} template_usefulness_bps={} hashrate_hps={} submit_total={}",
        external_mining_template_health,
        external_mining_stale_work_submit_rejections,
        external_mining_stale_work_template_invalidations,
        external_mining_template_stale_submit_ratio_bps,
        external_mining_worker_efficiency_bps,
        external_mining_stale_efficiency_bps,
        external_mining_template_usefulness_bps,
        external_mining_hashrate_hps,
        external_mining_submit_total
    );
    let external_mining_surface_health = if external_mining_submit_outcome_counter_delta != 0
        || external_mining_rejection_counter_delta != 0
    {
        "counter_mismatch"
    } else if runtime.external_mining_submit_rejected > 0 {
        "degraded"
    } else {
        "healthy"
    };

    let p2p_tx_relay_total_events = p2p_recovery
        .tx_outbound_duplicates_suppressed
        .saturating_add(p2p_recovery.tx_outbound_first_seen_relayed)
        .saturating_add(p2p_recovery.tx_outbound_recovery_relayed)
        .saturating_add(p2p_recovery.tx_outbound_priority_relayed);
    let p2p_tx_relay_duplicate_ratio_bps = if p2p_tx_relay_total_events == 0 {
        0
    } else {
        (p2p_recovery.tx_outbound_duplicates_suppressed as u64)
            .saturating_mul(10_000)
            .saturating_div(p2p_tx_relay_total_events as u64)
            .min(10_000)
    };
    let p2p_tx_relay_budget_suppression_ratio_bps = if p2p_tx_relay_total_events == 0 {
        0
    } else {
        (p2p_recovery.tx_outbound_budget_suppressed as u64)
            .saturating_mul(10_000)
            .saturating_div(p2p_tx_relay_total_events as u64)
            .min(10_000)
    };
    let p2p_block_relay_total_events = p2p_recovery
        .block_outbound_duplicates_suppressed
        .saturating_add(p2p_recovery.block_outbound_first_seen_relayed)
        .saturating_add(p2p_recovery.block_outbound_recovery_relayed);
    let p2p_block_relay_duplicate_ratio_bps = if p2p_block_relay_total_events == 0 {
        0
    } else {
        (p2p_recovery.block_outbound_duplicates_suppressed as u64)
            .saturating_mul(10_000)
            .saturating_div(p2p_block_relay_total_events as u64)
            .min(10_000)
    };
    let p2p_peer_health_total = p2p_recovery
        .peer_health_healthy
        .saturating_add(p2p_recovery.peer_health_degraded)
        .saturating_add(p2p_recovery.peer_health_recovering);
    let p2p_peer_health_counters_coherent = p2p_peer_health_total
        >= p2p_recovery.peers_under_cooldown
        && p2p_peer_health_total >= p2p_recovery.peers_under_flap_guard;
    let tx_inbound_outcome_total = runtime
        .tx_inbound_accepted_total
        .saturating_add(runtime.tx_inbound_dropped_total);
    let tx_inbound_counter_delta = i64::try_from(runtime.tx_inbound_total).unwrap_or(i64::MAX)
        - i64::try_from(tx_inbound_outcome_total).unwrap_or(i64::MAX);
    let tx_drop_reason_total = runtime
        .dropped_p2p_txs_duplicate_mempool
        .saturating_add(runtime.dropped_p2p_txs_duplicate_confirmed)
        .saturating_add(runtime.dropped_p2p_txs_accept_failed)
        .saturating_add(runtime.dropped_p2p_txs_persist_failed);
    let tx_drop_reason_counter_delta = i64::try_from(runtime.dropped_p2p_txs).unwrap_or(i64::MAX)
        - i64::try_from(tx_drop_reason_total).unwrap_or(i64::MAX);
    let tx_rebroadcast_outcome_total = runtime
        .tx_rebroadcast_success
        .saturating_add(runtime.tx_rebroadcast_failed);
    let tx_rebroadcast_outcome_counter_delta = i64::try_from(runtime.tx_rebroadcast_attempts)
        .unwrap_or(i64::MAX)
        - i64::try_from(tx_rebroadcast_outcome_total).unwrap_or(i64::MAX);
    let sync_blocks_request_backlog = runtime
        .sync_pipeline
        .counters
        .blocks_requested
        .saturating_sub(runtime.sync_pipeline.counters.blocks_acquired);
    let sync_blocks_validation_backlog = runtime
        .sync_pipeline
        .counters
        .blocks_acquired
        .saturating_sub(runtime.sync_pipeline.counters.blocks_applied);
    let sync_catchup = sync_catchup_view(&runtime, now);
    let sync_counters_coherent = rollup.sync_counters_coherent;
    let mempool_surface_health = mempool_combined_pressure_tier.as_str();
    let p2p_surface_health = if !p2p_peer_health_counters_coherent {
        "counter_mismatch"
    } else if p2p_recovery.peers_with_recent_failures > 0 || p2p_recovery.peer_health_recovering > 0
    {
        "degraded"
    } else {
        "healthy"
    };

    let pending_missing_parents = pulsedag_core::pending_missing_parent_count(&chain);
    let mut readiness_reasons = Vec::new();
    if !p2p_recovery.enabled {
        readiness_reasons.push("p2p is disabled".to_string());
    }
    if p2p_recovery.enabled && p2p_recovery.peer_count == 0 {
        readiness_reasons.push("no connected peers".to_string());
    }
    if p2p_recovery.enabled && p2p_recovery.listening_addresses.is_empty() {
        readiness_reasons.push("no listening addresses reported".to_string());
    }
    if runtime.pending_block_requests > 0 {
        readiness_reasons.push(format!(
            "{} pending block request(s)",
            runtime.pending_block_requests
        ));
    }
    if pending_missing_parents > 0 {
        readiness_reasons.push(format!(
            "{} pending missing parent(s)",
            pending_missing_parents
        ));
    }
    if !chain.orphan_blocks.is_empty() {
        readiness_reasons.push(format!(
            "{} orphan block(s) queued",
            chain.orphan_blocks.len()
        ));
    }
    if runtime.sync_pipeline.last_error.is_some() || runtime.sync_state == "degraded" {
        readiness_reasons.push("sync pipeline reports degraded state".to_string());
    }

    Json(ApiResponse::ok(RuntimeStatusData {
        started_at_unix: runtime.started_at_unix,
        uptime_secs,
        burn_in_target_days,
        burn_in_elapsed_days,
        burn_in_remaining_days,
        node_runtime_surface_health: rollup.node_runtime_surface_health.clone(),
        runtime_alert_classes: rollup.runtime_alert_classes.clone(),
        incident_primary_surface: rollup.incident_primary_surface.clone(),
        incident_summary: rollup.incident_summary.clone(),
        incident_indicators: rollup.incident_indicators.clone(),
        incident_snapshot: runtime_incident_snapshot(&rollup, 0, 0),
        remediation_summary: rollup.remediation_summary.clone(),
        no_go_escalation: rollup.no_go_escalation,
        no_go_reasons: rollup.no_go_reasons.clone(),
        node_health_slo_bps: rollup.node_health_slo_bps,
        sync_health_slo_bps: rollup.sync_health_slo_bps,
        p2p_health_slo_bps: rollup.p2p_health_slo_bps,
        mempool_health_slo_bps: rollup.mempool_health_slo_bps,
        mining_health_slo_bps: rollup.mining_health_slo_bps,
        runtime_health_slo_bps: rollup.runtime_health_slo_bps,
        accepted_p2p_blocks: runtime.accepted_p2p_blocks,
        rejected_p2p_blocks: runtime.rejected_p2p_blocks,
        duplicate_p2p_blocks: runtime.duplicate_p2p_blocks,
        queued_orphan_blocks: runtime.queued_orphan_blocks,
        adopted_orphan_blocks: runtime.adopted_orphan_blocks,
        accepted_p2p_txs: runtime.accepted_p2p_txs,
        rejected_p2p_txs: runtime.rejected_p2p_txs,
        duplicate_p2p_txs: runtime.duplicate_p2p_txs,
        dropped_p2p_txs: runtime.dropped_p2p_txs,
        dropped_p2p_txs_duplicate_mempool: runtime.dropped_p2p_txs_duplicate_mempool,
        dropped_p2p_txs_duplicate_confirmed: runtime.dropped_p2p_txs_duplicate_confirmed,
        dropped_p2p_txs_accept_failed: runtime.dropped_p2p_txs_accept_failed,
        dropped_p2p_txs_persist_failed: runtime.dropped_p2p_txs_persist_failed,
        tx_rebroadcast_attempts: runtime.tx_rebroadcast_attempts,
        tx_rebroadcast_success: runtime.tx_rebroadcast_success,
        tx_rebroadcast_failed: runtime.tx_rebroadcast_failed,
        tx_rebroadcast_skipped_no_p2p: runtime.tx_rebroadcast_skipped_no_p2p,
        tx_rebroadcast_skipped_no_peers: runtime.tx_rebroadcast_skipped_no_peers,
        last_tx_rebroadcast_unix: runtime.last_tx_rebroadcast_unix,
        last_tx_rebroadcast_error: runtime.last_tx_rebroadcast_error.clone(),
        tx_inbound_counters_coherent: tx_inbound_counter_delta == 0,
        tx_inbound_counter_delta,
        tx_drop_reason_counters_coherent: tx_drop_reason_counter_delta == 0,
        tx_drop_reason_counter_delta,
        tx_rebroadcast_outcomes_coherent: tx_rebroadcast_outcome_counter_delta == 0,
        tx_rebroadcast_outcome_counter_delta,
        tx_propagation_health: rollup.tx_propagation_health.clone(),
        tx_inbound_total: runtime.tx_inbound_total,
        tx_inbound_accepted_total: runtime.tx_inbound_accepted_total,
        tx_inbound_rejected_total: runtime.tx_inbound_rejected_total,
        tx_inbound_dropped_total: runtime.tx_inbound_dropped_total,
        last_tx_accept_unix: runtime.last_tx_accept_unix,
        last_tx_reject_unix: runtime.last_tx_reject_unix,
        last_tx_drop_unix: runtime.last_tx_drop_unix,
        last_tx_drop_reason: runtime.last_tx_drop_reason.clone(),
        last_tx_drop_txid: runtime.last_tx_drop_txid.clone(),
        tx_drop_reasons: runtime.tx_drop_reasons.clone(),
        mempool_transactions,
        mempool_max_transactions,
        mempool_orphan_transactions,
        mempool_max_orphans,
        mempool_pending_transactions,
        mempool_capacity_remaining_transactions,
        mempool_pressure_bps: mempool_pressure_bps_value,
        mempool_orphan_pressure_bps: mempool_orphan_pressure_bps_value,
        mempool_pressure_tier: mempool_pressure_tier.as_str().to_string(),
        mempool_orphan_pressure_tier: mempool_orphan_pressure_tier.as_str().to_string(),
        mempool_backpressure_active,
        mempool_backpressure_signal: mempool_backpressure_signal.to_string(),
        mempool_surface_health: mempool_surface_health.to_string(),
        mempool_admitted_total: chain.mempool.counters.accepted_total,
        mempool_rejected_total: chain.mempool.counters.rejected_total,
        mempool_rejected_low_priority_total: chain.mempool.counters.rejected_low_priority_total,
        mempool_evicted_total: chain.mempool.counters.evicted_total,
        mempool_pressure_events_total: chain.mempool.counters.pressure_events_total,
        mempool_reconcile_runs_total: chain.mempool.counters.reconcile_runs_total,
        mempool_reconcile_removed_total: chain.mempool.counters.reconcile_removed_total,
        mempool_orphaned_total: chain.mempool.counters.orphaned_total,
        mempool_orphan_promoted_total: chain.mempool.counters.orphan_promoted_total,
        mempool_orphan_dropped_total: chain.mempool.counters.orphan_dropped_total,
        mempool_orphan_pruned_total: chain.mempool.counters.orphan_pruned_total,
        accepted_mined_blocks: runtime.accepted_mined_blocks,
        rejected_mined_blocks: runtime.rejected_mined_blocks,
        external_mining_templates_emitted: runtime.external_mining_templates_emitted,
        external_mining_templates_invalidated: runtime.external_mining_templates_invalidated,
        external_mining_stale_work_detected: runtime.external_mining_stale_work_detected,
        template_selected_parent: runtime.template_selected_parent.clone(),
        template_parent_count: runtime.template_parent_count,
        template_blue_score: runtime.template_blue_score,
        template_merge_set_size: runtime.template_merge_set_size,
        template_stale_reject_total: runtime.template_stale_reject_total,
        duplicate_tx_filtered_total: runtime.duplicate_tx_filtered_total,
        external_mining_submit_accepted: runtime.external_mining_submit_accepted,
        external_mining_submit_rejected: runtime.external_mining_submit_rejected,
        external_mining_rejected_invalid_pow: runtime.external_mining_rejected_invalid_pow,
        external_mining_rejected_stale_template: runtime.external_mining_rejected_stale_template,
        external_mining_rejected_unknown_template: runtime
            .external_mining_rejected_unknown_template,
        external_mining_rejected_submit_block_error: runtime
            .external_mining_rejected_submit_block_error,
        external_mining_rejected_duplicate_block: runtime.external_mining_rejected_duplicate_block,
        external_mining_rejected_invalid_block: runtime.external_mining_rejected_invalid_block,
        external_mining_rejected_chain_id_mismatch: runtime
            .external_mining_rejected_chain_id_mismatch,
        external_mining_rejected_internal_error: runtime.external_mining_rejected_internal_error,
        external_mining_rejected_storage_error: runtime.external_mining_rejected_storage_error,
        external_mining_last_template_id: runtime.external_mining_last_template_id.clone(),
        external_mining_last_rejection_kind: runtime.external_mining_last_rejection_kind.clone(),
        external_mining_last_rejection_reason: runtime
            .external_mining_last_rejection_reason
            .clone(),
        external_mining_last_invalid_pow_reason: runtime
            .external_mining_last_invalid_pow_reason
            .clone(),
        external_mining_submit_inflight: runtime.external_mining_submit_inflight,
        external_mining_submit_started_total: runtime.external_mining_submit_started_total,
        external_mining_submit_completed_total: runtime.external_mining_submit_completed_total,
        external_mining_submit_timeout_total: runtime.external_mining_submit_timeout_total,
        external_mining_submit_actor_queue_len: runtime.external_mining_submit_actor_queue_len,
        external_mining_submit_actor_queue_full_total: runtime
            .external_mining_submit_actor_queue_full_total,
        external_mining_submit_actor_timeout_total: runtime
            .external_mining_submit_actor_timeout_total,
        external_mining_submit_actor_completed_total: runtime
            .external_mining_submit_actor_completed_total,
        external_mining_submit_actor_oldest_pending_age_ms: runtime
            .external_mining_submit_actor_oldest_pending_age_ms,
        external_mining_last_submit_phase: runtime.external_mining_last_submit_phase.clone(),
        external_mining_last_submit_duration_ms: runtime.external_mining_last_submit_duration_ms,
        external_mining_max_submit_duration_ms: runtime.external_mining_max_submit_duration_ms,
        external_mining_submit_lock_wait_ms: runtime.external_mining_submit_lock_wait_ms,
        external_mining_submit_accept_ms: runtime.external_mining_submit_accept_ms,
        external_mining_submit_post_accept_ms: runtime.external_mining_submit_post_accept_ms,
        external_mining_submit_total,
        pulsedag_blocks_accepted_total: runtime.pulsedag_blocks_accepted_total,
        pulsedag_blocks_rejected_total: runtime.pulsedag_blocks_rejected_total,
        pulsedag_invalid_pow_total: runtime.pulsedag_invalid_pow_total,
        pulsedag_mining_templates_total: runtime.pulsedag_mining_templates_total,
        pulsedag_mining_submits_total: runtime.pulsedag_mining_submits_total,
        pulsedag_p2p_blocks_received_total: runtime.pulsedag_p2p_blocks_received_total,
        pulsedag_sync_missing_parents_total: runtime.pulsedag_sync_missing_parents_total,
        external_mining_submit_outcome_total,
        external_mining_submit_outcome_counters_coherent:
            external_mining_submit_outcome_counter_delta == 0,
        external_mining_submit_outcome_counter_delta,
        external_mining_rejection_reason_total,
        external_mining_rejection_counters_coherent: external_mining_rejection_counter_delta == 0,
        external_mining_rejection_counter_delta,
        external_mining_stale_work_submit_rejections,
        external_mining_stale_work_template_invalidations,
        external_mining_template_health: external_mining_template_health.to_string(),
        external_mining_template_stale_submit_ratio_bps,
        external_mining_hashrate_hps,
        external_mining_worker_efficiency_bps,
        external_mining_stale_efficiency_bps,
        external_mining_template_usefulness_bps,
        external_mining_template_rollup,
        external_mining_surface_health: external_mining_surface_health.to_string(),
        startup_snapshot_exists: runtime.startup_snapshot_exists,
        startup_persisted_block_count: runtime.startup_persisted_block_count,
        startup_persisted_max_height: runtime.startup_persisted_max_height,
        startup_consistency_issue_count: runtime.startup_consistency_issue_count,
        startup_recovery_mode: runtime.startup_recovery_mode.clone(),
        startup_rebuild_reason: runtime.startup_rebuild_reason.clone(),
        startup_path: rollup.startup_path.clone(),
        startup_bootstrap_mode: rollup.startup_bootstrap_mode.clone(),
        startup_status_summary: rollup.startup_status_summary.clone(),
        startup_fastboot_used: rollup.startup_fastboot_used,
        startup_snapshot_detected: rollup.startup_snapshot_detected,
        startup_snapshot_validated: rollup.startup_snapshot_validated,
        startup_delta_applied: rollup.startup_delta_applied,
        startup_replay_required: rollup.startup_replay_required,
        startup_fallback_reason: rollup.startup_fallback_reason.clone(),
        startup_duration_ms: runtime.startup_duration_ms,
        last_self_audit_unix: runtime.last_self_audit_unix,
        last_self_audit_ok: runtime.last_self_audit_ok,
        last_self_audit_issue_count: runtime.last_self_audit_issue_count,
        last_self_audit_message: runtime.last_self_audit_message.clone(),
        recovery_confidence: rollup.recovery_confidence.clone(),
        recovery_confidence_reason: rollup.recovery_confidence_reason.clone(),
        recovery_confidence_non_misleading: rollup.recovery_confidence_non_misleading,
        last_observed_best_height: runtime.last_observed_best_height,
        last_height_change_unix: runtime.last_height_change_unix,
        active_alerts: runtime.active_alerts.clone(),
        snapshot_auto_every_blocks: runtime.snapshot_auto_every_blocks,
        auto_prune_enabled: runtime.auto_prune_enabled,
        auto_prune_every_blocks: runtime.auto_prune_every_blocks,
        prune_keep_recent_blocks: runtime.prune_keep_recent_blocks,
        prune_require_snapshot: runtime.prune_require_snapshot,
        last_snapshot_height: runtime.last_snapshot_height,
        last_snapshot_unix: runtime.last_snapshot_unix,
        last_prune_height: runtime.last_prune_height,
        last_prune_unix: runtime.last_prune_unix,
        sync_phase: runtime.sync_pipeline.phase,
        sync_surface_health: rollup.sync_surface_health.clone(),
        sync_counters_coherent,
        sync_last_transition_unix: runtime.sync_pipeline.last_transition_unix,
        sync_completed_cycles: runtime.sync_pipeline.completed_cycles,
        sync_restart_count: runtime.sync_pipeline.restart_count,
        sync_last_error: runtime.sync_pipeline.last_error.clone(),
        sync_selected_peer: runtime.sync_pipeline.selected_peer.clone(),
        sync_selection_version: runtime.sync_pipeline.selection_version,
        sync_fallback_count: runtime.sync_pipeline.fallback_count,
        sync_timeout_fallback_count: runtime.sync_pipeline.timeout_fallback_count,
        sync_last_fallback_reason: runtime.sync_pipeline.last_fallback_reason.clone(),
        sync_last_fallback_peer: runtime.sync_pipeline.last_fallback_peer.clone(),
        sync_counters: runtime.sync_pipeline.counters.clone(),
        sync_blocks_request_backlog,
        sync_blocks_validation_backlog,
        sync_catchup_stage: sync_catchup.stage,
        sync_lag_blocks: sync_catchup.lag_blocks,
        sync_lag_band: sync_catchup.lag_band,
        sync_catchup_progress_bps: sync_catchup.progress_bps,
        sync_catchup_summary: sync_catchup.summary,
        sync_recovery_reason: sync_catchup.recovery_reason,
        target_block_interval_secs: snapshot.policy.target_block_interval_secs,
        window_size: snapshot.policy.window_size,
        retarget_multiplier_bps: snapshot.retarget_multiplier_bps,
        retarget_min_bps: snapshot.retarget_min_bps,
        retarget_max_bps: snapshot.retarget_max_bps,
        retarget_was_clamped: snapshot.retarget_was_clamped,
        retarget_rationale: snapshot.retarget_rationale,
        retarget_signal_quality: snapshot.retarget_signal_quality,
        suggested_difficulty: snapshot.suggested_difficulty,
        p2p_peer_reconnect_attempts: p2p_recovery.reconnect_attempts,
        p2p_peer_recovery_success_count: p2p_recovery.recovery_success_count,
        p2p_last_peer_recovery_unix: p2p_recovery.last_recovery_unix,
        p2p_peer_cooldown_suppressed_count: p2p_recovery.cooldown_suppressed_count,
        p2p_peer_flap_suppressed_count: p2p_recovery.flap_suppressed_count,
        p2p_peer_message_rate_limited_count: p2p_recovery.message_rate_limited_count,
        p2p_peer_effective_count: 0,
        p2p_peer_min_target_missed_total: 0,
        p2p_peer_cooldown_bypassed_for_connectivity_total: 0,
        p2p_peer_rate_limit_recovery_suppressed_total: 0,
        p2p_peer_rate_limit_by_kind_total: Default::default(),
        p2p_peer_suppressed_dial_count: p2p_recovery.suppressed_dial_count,
        p2p_peers_under_cooldown: p2p_recovery.peers_under_cooldown,
        p2p_peers_under_flap_guard: p2p_recovery.peers_under_flap_guard,
        p2p_peer_lifecycle_watch: p2p_recovery.peer_lifecycle_watch,
        p2p_peer_lifecycle_cooldown: p2p_recovery.peer_lifecycle_cooldown,
        p2p_degraded_mode: p2p_recovery.degraded_mode.clone(),
        p2p_connection_shaping_active: p2p_recovery.connection_shaping_active,
        p2p_last_peer_seen_unix: p2p_recovery.last_peer_seen_unix,
        p2p_peers_with_recent_failures: p2p_recovery.peers_with_recent_failures,
        p2p_connected_peers_are_real_network: p2p_recovery.connected_peers_are_real_network,
        p2p_peer_health_healthy: p2p_recovery.peer_health_healthy,
        p2p_peer_health_degraded: p2p_recovery.peer_health_degraded,
        p2p_peer_health_recovering: p2p_recovery.peer_health_recovering,
        p2p_peer_health_total,
        p2p_peer_health_counters_coherent,
        p2p_surface_health: p2p_surface_health.to_string(),
        p2p_tx_outbound_duplicates_suppressed: p2p_recovery.tx_outbound_duplicates_suppressed,
        p2p_tx_outbound_first_seen_relayed: p2p_recovery.tx_outbound_first_seen_relayed,
        p2p_tx_outbound_recovery_relayed: p2p_recovery.tx_outbound_recovery_relayed,
        p2p_tx_outbound_priority_relayed: p2p_recovery.tx_outbound_priority_relayed,
        p2p_tx_outbound_budget_suppressed: p2p_recovery.tx_outbound_budget_suppressed,
        p2p_tx_relay_total_events,
        p2p_tx_relay_duplicate_ratio_bps,
        p2p_tx_relay_budget_suppression_ratio_bps,
        p2p_block_outbound_duplicates_suppressed: p2p_recovery.block_outbound_duplicates_suppressed,
        p2p_block_outbound_first_seen_relayed: p2p_recovery.block_outbound_first_seen_relayed,
        p2p_block_outbound_recovery_relayed: p2p_recovery.block_outbound_recovery_relayed,
        p2p_block_relay_total_events,
        p2p_block_relay_duplicate_ratio_bps,
        p2p_inbound_duplicates_suppressed: p2p_recovery.inbound_duplicates_suppressed,
        p2p_tx_inbound_received: p2p_recovery.tx_inbound_received,
        p2p_tx_inbound_accepted: p2p_recovery.tx_inbound_accepted,
        p2p_tx_inbound_duplicate: p2p_recovery.tx_inbound_duplicate,
        p2p_tx_inbound_invalid: p2p_recovery.tx_inbound_invalid,
        p2p_tx_relayed: p2p_recovery.tx_relayed,
        p2p_tx_relay_suppressed_budget: p2p_recovery.tx_relay_suppressed_budget,
        p2p_tx_relay_suppressed_duplicate: p2p_recovery.tx_relay_suppressed_duplicate,
        p2p_queued_block_messages: p2p_recovery.queued_block_messages,
        p2p_queued_non_block_messages: p2p_recovery.queued_non_block_messages,
        p2p_queue_max_depth: p2p_recovery.queue_max_depth,
        p2p_dequeued_block_messages: p2p_recovery.dequeued_block_messages,
        p2p_dequeued_non_block_messages: p2p_recovery.dequeued_non_block_messages,
        p2p_queue_block_priority_picks: p2p_recovery.queue_block_priority_picks,
        p2p_queue_non_block_fair_picks: p2p_recovery.queue_non_block_fair_picks,
        p2p_queue_starvation_relief_picks: p2p_recovery.queue_starvation_relief_picks,
        p2p_queue_backpressure_drops: p2p_recovery.queue_backpressure_drops,
        p2p_enabled: p2p_recovery.enabled,
        p2p_mode: if p2p_recovery.enabled {
            p2p_recovery.mode.clone()
        } else {
            "disabled".to_string()
        },
        p2p_peer_count: p2p_recovery.peer_count,
        p2p_listening_addresses: p2p_recovery.listening_addresses.clone(),
        p2p_topics: p2p_recovery.topics.clone(),
        pending_block_requests: runtime.pending_block_requests,
        pending_missing_parents,
        sync_state: runtime.sync_state.clone(),
        selected_sync_peer: runtime
            .sync_pipeline
            .selected_peer
            .clone()
            .or_else(|| p2p_recovery.selected_sync_peer.clone()),
        last_accepted_peer_block: runtime.last_accepted_peer_block.clone(),
        last_rejected_peer_block_reason: runtime.last_rejected_peer_block_reason.clone(),
        p2p_ready_for_private_rehearsal: readiness_reasons.is_empty(),
        readiness_reasons,
    }))
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default, clippy::useless_vec)]
#[path = "runtime_tests/tests.rs"]
mod tests;

#[derive(Debug, Deserialize)]
pub struct RuntimeEventsQuery {
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct RuntimeEventStreamQuery {
    pub poll_interval_ms: Option<u64>,
    pub scan_limit: Option<usize>,
    pub emit_limit: Option<usize>,
    pub heartbeat_secs: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct RuntimeEventsData {
    pub count: usize,
    pub events: Vec<pulsedag_storage::RuntimeEvent>,
}

pub async fn get_runtime_events<S: RpcStateLike>(
    State(state): State<S>,
    Query(query): Query<RuntimeEventsQuery>,
) -> Json<ApiResponse<RuntimeEventsData>> {
    let limit = query.limit.unwrap_or(20).min(200);
    match state.storage().list_runtime_events(limit) {
        Ok(events) => Json(ApiResponse::ok(RuntimeEventsData {
            count: events.len(),
            events,
        })),
        Err(e) => Json(ApiResponse::err("RUNTIME_EVENTS_ERROR", e.to_string())),
    }
}

#[derive(Debug, Serialize)]
pub struct RuntimeEventsSummaryData {
    pub scanned_event_count: usize,
    pub by_kind: BTreeMap<String, usize>,
    pub by_level: BTreeMap<String, usize>,
    pub runtime_surface_rollup: RuntimeSurfaceRollup,
    pub incident_snapshot: RuntimeIncidentSnapshot,
    pub trend_windows: Vec<RuntimeTrendWindow>,
}

pub async fn get_runtime_events_summary<S: RpcStateLike>(
    State(state): State<S>,
    Query(query): Query<RuntimeEventsQuery>,
) -> Json<ApiResponse<RuntimeEventsSummaryData>> {
    let limit = query.limit.unwrap_or(200).min(2000);
    let runtime_handle = state.runtime();
    let runtime = runtime_handle.read().await;
    let rollup = runtime_surface_rollup(&runtime);
    match state.storage().list_runtime_events(limit) {
        Ok(events) => {
            let mut by_kind = BTreeMap::new();
            let mut by_level = BTreeMap::new();
            for event in &events {
                *by_kind.entry(event.kind.clone()).or_insert(0) += 1;
                *by_level.entry(event.level.clone()).or_insert(0) += 1;
            }
            let warn_or_error_count = by_level.get("warn").copied().unwrap_or(0)
                + by_level.get("error").copied().unwrap_or(0);
            let now_unix = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let trend_windows = build_runtime_trend_windows(&events, &rollup, now_unix);
            let incident_snapshot =
                runtime_incident_snapshot(&rollup, warn_or_error_count, events.len());
            Json(ApiResponse::ok(RuntimeEventsSummaryData {
                scanned_event_count: events.len(),
                by_kind,
                by_level,
                runtime_surface_rollup: rollup,
                incident_snapshot,
                trend_windows,
            }))
        }
        Err(e) => Json(ApiResponse::err(
            "RUNTIME_EVENTS_SUMMARY_ERROR",
            e.to_string(),
        )),
    }
}

#[derive(Debug, Serialize)]
struct RuntimeEventStreamEnvelope {
    sequence: u64,
    dropped_count: usize,
    event: pulsedag_storage::RuntimeEvent,
}

#[derive(Debug)]
struct StreamDeduper {
    seen: VecDeque<String>,
    seen_lookup: HashSet<String>,
    cap: usize,
}

impl StreamDeduper {
    fn new(cap: usize) -> Self {
        Self {
            seen: VecDeque::with_capacity(cap),
            seen_lookup: HashSet::with_capacity(cap),
            cap,
        }
    }

    fn unseen<'a>(
        &mut self,
        events: impl IntoIterator<Item = &'a pulsedag_storage::RuntimeEvent>,
    ) -> Vec<pulsedag_storage::RuntimeEvent> {
        let mut unseen = Vec::new();
        for event in events {
            let key = format!(
                "{}|{}|{}|{}",
                event.timestamp_unix, event.level, event.kind, event.message
            );
            if self.seen_lookup.contains(&key) {
                continue;
            }
            self.remember(key);
            unseen.push(event.clone());
        }
        unseen
    }

    fn remember(&mut self, key: String) {
        self.seen_lookup.insert(key.clone());
        self.seen.push_back(key);
        if self.seen.len() > self.cap {
            if let Some(old) = self.seen.pop_front() {
                self.seen_lookup.remove(&old);
            }
        }
    }
}

pub async fn get_runtime_events_stream<S: RpcStateLike>(
    State(state): State<S>,
    Query(query): Query<RuntimeEventStreamQuery>,
) -> Sse<impl futures_core::Stream<Item = Result<Event, Infallible>>> {
    let poll_interval_ms = query.poll_interval_ms.unwrap_or(500).clamp(100, 5_000);
    let scan_limit = query.scan_limit.unwrap_or(200).clamp(20, 1_000);
    let emit_limit = query.emit_limit.unwrap_or(32).clamp(1, 200);
    let heartbeat_secs = query.heartbeat_secs.unwrap_or(15).clamp(5, 60);
    let storage = state.storage();
    let event_stream =
        build_runtime_events_stream(storage, poll_interval_ms, scan_limit, emit_limit);
    Sse::new(event_stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(heartbeat_secs))
            .text("keep-alive"),
    )
}

fn build_runtime_events_stream(
    storage: std::sync::Arc<pulsedag_storage::Storage>,
    poll_interval_ms: u64,
    scan_limit: usize,
    emit_limit: usize,
) -> impl futures_core::Stream<Item = Result<Event, Infallible>> {
    let mut ticker = tokio::time::interval(Duration::from_millis(poll_interval_ms));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    stream! {
        let mut sequence = 0u64;
        let mut deduper = StreamDeduper::new(scan_limit.saturating_mul(4));
        loop {
            ticker.tick().await;
            let events = match storage.list_runtime_events(scan_limit) {
                Ok(events) => events,
                Err(err) => {
                    let payload: ApiResponse<()> = ApiResponse::err(
                        "RUNTIME_EVENTS_STREAM_ERROR",
                        format!("event stream poll failed: {err}"),
                    );
                    if let Ok(data) = serde_json::to_string(&payload) {
                        yield Ok(Event::default().event("error").data(data));
                    }
                    continue;
                }
            };
            let unseen = deduper.unseen(events.iter());
            if unseen.is_empty() {
                continue;
            }
            let dropped_count = unseen.len().saturating_sub(emit_limit);
            for event in unseen.into_iter().skip(dropped_count) {
                sequence = sequence.saturating_add(1);
                let envelope = RuntimeEventStreamEnvelope {
                    sequence,
                    dropped_count,
                    event,
                };
                if let Ok(data) = serde_json::to_string(&envelope) {
                    yield Ok(Event::default().event("runtime_event").data(data));
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::useless_vec)]
#[path = "runtime_tests/stream_tests.rs"]
mod stream_tests;

#[cfg(test)]
#[path = "runtime_tests/startup_tests.rs"]
mod startup_tests;

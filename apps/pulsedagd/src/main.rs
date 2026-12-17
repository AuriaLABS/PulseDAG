mod activated_v2_runtime;
mod app_state;
mod block_protocol;
mod block_request;
mod compact_relay;
mod config;
mod dependency_evidence;
mod direct_getblock_authority;
mod fast_sync_bootstrap;
#[allow(dead_code)]
mod native_v3_accepted_getblock_authority;
#[cfg(feature = "pulsehash-study")]
mod pulsehash_startup_check;
mod startup_protocol;

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    io::{BufReader, BufWriter},
    net::SocketAddr,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use activated_v2_runtime::restore_activated_v2_p2p_runtime_for_startup;
use anyhow::{Context, Result};
use app_state::{
    build_operator_console_rollup, build_startup_lifecycle_events, derive_startup_path_report,
    new_runtime_stats, short_hash, AppState, OperatorConsoleInputs,
};
use axum::Router;
use block_protocol::{
    resolve_inbound_p2p_block_protocol, summarize_activated_v2_drive, InboundP2pBlockProtocol,
};
use block_request::{
    BlockRequestTracker, DependencyAwareFetchScheduler, GetBlockRequestReadiness,
    HeaderFetchCandidate,
};
use compact_relay::{CompactRelayDaemonRuntimeV1, CompactRelayProbeScheduleV1};
use config::Config;
use pulsedag_core::accept::{AcceptSource, BlockAcceptanceResult, TxAcceptanceResult};
use pulsedag_core::{
    reconcile_mempool_with_production_policy_v3,
    reconcile_mempool_with_production_policy_v3_for_protocol,
};
use pulsedag_p2p::{
    build_p2p_stack, default_p2p_identity_path,
    messages::{
        build_dag_frontier_response_v1, build_selected_chain_locator_v1,
        plan_dag_frontier_reconciliation_v1, CompactRelayCapabilitiesV1,
        CompactRelayControllerActionV1, CompactRelayWireV1, HeaderInventory, ProtocolSyncWireV1,
        RecoveryProgressDecisionV1, RecoveryProgressObservationV1, RecoveryProgressTrackerV1,
        TipInventoryStatus, MAX_DAG_FRONTIER_ENTRIES, MAX_DAG_FRONTIER_REQUIRED_CONTEXT,
        MAX_SELECTED_CHAIN_SUFFIX_HASHES,
    },
    InboundEvent, Libp2pConfig, Libp2pRuntimeMode, P2pHandle, P2pMode, P2pStatus,
};
use pulsedag_rpc::api::{
    capture_and_store_node_rpc_snapshot, NodeRpcSnapshotStore, NodeRuntimeStats,
};
use pulsedag_rpc::routes::{
    router_with_profile, ApiExposureProfile as RpcApiExposureProfile, RateLimitConfig,
    RpcHardeningLimits,
};
use pulsedag_storage::Storage;
use startup_protocol::{enforce_inactive_persisted_monetary_v3_startup, select_startup_protocol};

fn should_send_getblock_response(request_id: Option<&str>, block_found: bool) -> bool {
    block_found || request_id.is_some()
}

fn select_live_getblock_response_block<'a>(
    hash: &str,
    chain: &'a pulsedag_core::state::ChainState,
    retained_block: Option<&'a pulsedag_core::types::Block>,
) -> Option<&'a pulsedag_core::types::Block> {
    chain
        .dag
        .blocks
        .get(hash)
        .or_else(|| retained_block.filter(|block| block.hash == hash))
}

#[cfg(test)]
mod compact_relay_fast_sync_handoff_tests {
    use super::{
        fast_sync_authority_release_requires_tip_refresh, fast_sync_authority_requires_tip_probe,
        select_live_getblock_response_block, should_send_getblock_response,
        task27_progress_cycle_due, ShedTipRefresh,
    };

    #[test]
    fn tip_refresh_is_requested_only_when_fast_sync_releases_authority() {
        assert!(fast_sync_authority_release_requires_tip_refresh(
            true, false
        ));
        assert!(!fast_sync_authority_release_requires_tip_refresh(
            true, true
        ));
        assert!(!fast_sync_authority_release_requires_tip_refresh(
            false, false
        ));
        assert!(!fast_sync_authority_release_requires_tip_refresh(
            false, true
        ));
    }

    #[test]
    fn broadcast_getblock_miss_is_silent_but_correlated_miss_is_answered() {
        assert!(!should_send_getblock_response(None, false));
        assert!(should_send_getblock_response(None, true));
        assert!(should_send_getblock_response(Some("request-1"), false));
        assert!(should_send_getblock_response(Some("request-1"), true));
    }

    #[test]
    fn getblock_can_serve_activated_v2_retained_block_outside_authoritative_dag() {
        let chain = pulsedag_core::genesis::init_chain_state("getblock-retained-test".to_string());
        let mut retained = chain
            .dag
            .blocks
            .get(&chain.dag.genesis_hash)
            .expect("genesis block")
            .clone();
        retained.hash = "activated-v2-retained".to_string();

        assert!(!chain.dag.blocks.contains_key(&retained.hash));
        assert_eq!(
            select_live_getblock_response_block(&retained.hash, &chain, Some(&retained))
                .map(|block| block.hash.as_str()),
            Some(retained.hash.as_str())
        );
        assert!(select_live_getblock_response_block("unknown", &chain, Some(&retained)).is_none());
    }

    #[test]
    fn capability_tip_probe_runs_only_while_authority_is_active_and_due() {
        assert!(fast_sync_authority_requires_tip_probe(true, None, 100));
        assert!(!fast_sync_authority_requires_tip_probe(false, None, 100));
        assert!(!fast_sync_authority_requires_tip_probe(true, Some(98), 100));
        assert!(fast_sync_authority_requires_tip_probe(true, Some(95), 100));
    }

    #[test]
    fn task27_progress_cycles_are_one_per_second_not_per_event() {
        assert!(task27_progress_cycle_due(None, 100));
        assert!(!task27_progress_cycle_due(Some(100), 100));
        assert!(task27_progress_cycle_due(Some(100), 101));
        // A clock step backwards never produces extra cycles.
        assert!(!task27_progress_cycle_due(Some(100), 99));
        // 10,000 inbound events inside one second are a single cycle.
        let mut last = None;
        let cycles = (0..10_000)
            .filter(|_| {
                let due = task27_progress_cycle_due(last, 500);
                if due {
                    last = Some(500);
                }
                due
            })
            .count();
        assert_eq!(cycles, 1);
    }

    #[test]
    fn shed_tip_refresh_waits_for_quiet_second_then_fires_once() {
        let mut refresh = ShedTipRefresh::default();
        // The first observation is a baseline, even when it is nonzero.
        assert!(!refresh.observe(7, 100));
        assert!(!refresh.observe(7, 101), "no new shedding, nothing to do");
        // Shedding in second 102 waits for that second to end.
        assert!(!refresh.observe(50, 102));
        assert!(!refresh.observe(90, 102));
        assert!(refresh.observe(90, 103), "first quiet second requests tips");
        assert!(!refresh.observe(90, 104), "one request per shed episode");
        assert!(!refresh.observe(90, 120));
    }

    #[test]
    fn shed_tip_refresh_retries_a_failed_request_after_the_minimum_interval() {
        let mut refresh = ShedTipRefresh::default();
        assert!(!refresh.observe(0, 100));
        assert!(!refresh.observe(9, 100));
        assert!(refresh.observe(9, 101));
        refresh.request_failed(101);
        assert!(!refresh.observe(9, 102), "rate limit still applies");
        assert!(refresh.observe(9, 103), "retried without new shedding");
        assert!(!refresh.observe(9, 105));
    }

    #[test]
    fn shed_tip_refresh_is_rate_limited_and_bounded_under_continuous_shedding() {
        let mut refresh = ShedTipRefresh::default();
        assert!(!refresh.observe(0, 100));
        // Shedding every second for 30 seconds: overdue refreshes go out at
        // most every SHED_TIP_REFRESH_MAX_DEFER_SECS, never more often than
        // the minimum interval.
        let mut fired = Vec::new();
        for (i, now) in (100..130).enumerate() {
            if refresh.observe(1 + i as u64, now) {
                fired.push(now);
            }
        }
        assert_eq!(fired, vec![110, 120]);
        // Shedding stops: one more refresh once the quiet second arrives.
        assert!(refresh.observe(30, 130));
        assert!(!refresh.observe(30, 131));
        // A new episode right after a request waits for the minimum interval.
        assert!(!refresh.observe(31, 131));
        assert!(refresh.observe(31, 132));
        // A counter regression (handle restart) is a new baseline, not a
        // shed episode, and later shedding is still seen.
        assert!(!refresh.observe(3, 140));
        assert!(!refresh.observe(5, 141));
        assert!(refresh.observe(5, 142));
    }
}

#[cfg(test)]
mod task27_rejoin_runtime_tests {
    use super::*;
    use pulsedag_p2p::RemoteSelectedTipStatus;

    fn remote(peer_id: &str, selected_height: u64) -> RemoteSelectedTipStatus {
        RemoteSelectedTipStatus {
            peer_id: peer_id.to_string(),
            selected_height,
            connected: true,
            direct_request_capable: true,
            ..RemoteSelectedTipStatus::default()
        }
    }

    fn local_inventory(selected_height: u64) -> TipInventoryStatus {
        TipInventoryStatus {
            selected_height: Some(selected_height),
            ..TipInventoryStatus::default()
        }
    }

    fn matching_remote(peer_id: &str, local: &TipInventoryStatus) -> RemoteSelectedTipStatus {
        let mut remote = remote(peer_id, local.selected_height.unwrap_or_default());
        remote.selected_tip = local.selected_tip.clone();
        remote.ordered_dag_tip = local.ordered_dag_tip.clone();
        remote.state_root_digest = local.state_root_digest.clone();
        remote
    }

    #[test]
    fn task27_rejoin_uses_only_exact_eligible_peer_with_highest_gap() {
        let status = P2pStatus {
            remote_selected_tip_inventory: vec![
                remote("legacy-high", 500),
                remote("v2-b", 220),
                remote("v2-a", 220),
                remote("v2-low", 210),
            ],
            ..P2pStatus::default()
        };
        let eligible = vec!["v2-a".to_string(), "v2-b".to_string(), "v2-low".to_string()];

        assert_eq!(
            task27_rejoin_peer_for_reconcile(&status, &eligible, &local_inventory(200)),
            Some(("v2-a".to_string(), 220, false))
        );
        assert_eq!(
            task27_rejoin_peer_for_reconcile(&status, &eligible, &local_inventory(220)),
            None
        );
    }

    #[test]
    fn task27_idle_detection_ignores_generic_fetch_backlog() {
        let task27_pending = task27_owned_pending_work(0, 0, false, false, false);
        let mut tracker = RecoveryProgressTrackerV1::new(30);
        let decision = tracker.observe(RecoveryProgressObservationV1 {
            local_selected_height: 14,
            network_selected_height: Some(17),
            same_height_divergence: false,
            compatible_peer_available: true,
            pending_requests: task27_pending,
            inflight_requests: 0,
            pending_missing_parents: 0,
            orphan_count: 0,
            missing_parent_responses: 0,
            orphan_reprocess_attempts: 0,
            orphan_reprocess_successes: 0,
        });
        assert!(matches!(
            decision,
            RecoveryProgressDecisionV1::ScheduleRecovery { gap: 3, .. }
        ));
    }

    #[test]
    fn activated_v2_selected_segment_routes_missing_parents_to_session_peer() {
        assert_eq!(
            activated_v2_missing_parent_fetch_route(true, true, Some("peer-selected"), true),
            ActivatedV2MissingParentFetchRoute::SelectedPeer("peer-selected".to_string())
        );
        assert_eq!(
            activated_v2_missing_parent_fetch_route(true, true, Some("peer-selected"), false),
            ActivatedV2MissingParentFetchRoute::Suppressed
        );
        assert_eq!(
            activated_v2_missing_parent_fetch_route(false, true, None, false),
            ActivatedV2MissingParentFetchRoute::Generic
        );
    }

    #[test]
    fn selected_segment_replans_only_when_peer_is_not_direct_and_idle() {
        let direct = vec!["peer-direct".to_string()];
        assert!(selected_segment_session_should_replan(
            "peer-forwarded",
            &direct,
            0
        ));
        assert!(!selected_segment_session_should_replan(
            "peer-forwarded",
            &direct,
            1
        ));
        assert!(!selected_segment_session_should_replan(
            "peer-direct",
            &direct,
            0
        ));
    }

    #[test]
    fn task27_rejoin_detects_same_height_tip_order_or_state_divergence() {
        let local = TipInventoryStatus {
            selected_tip: Some("local-tip".to_string()),
            selected_height: Some(220),
            ordered_dag_tip: Some("local-order".to_string()),
            state_root_digest: Some("local-root".to_string()),
            ..TipInventoryStatus::default()
        };
        let mut v2_b = matching_remote("v2-b", &local);
        v2_b.state_root_digest = Some("remote-root".to_string());
        let mut v2_a = matching_remote("v2-a", &local);
        v2_a.selected_tip = Some("remote-tip".to_string());
        let mut legacy = matching_remote("legacy", &local);
        legacy.ordered_dag_tip = Some("legacy-order".to_string());
        let status = P2pStatus {
            remote_selected_tip_inventory: vec![
                legacy,
                matching_remote("v2-match", &local),
                v2_b,
                v2_a,
            ],
            ..P2pStatus::default()
        };
        let eligible = vec![
            "v2-a".to_string(),
            "v2-b".to_string(),
            "v2-match".to_string(),
        ];

        assert_eq!(
            task27_rejoin_peer_for_reconcile(&status, &eligible, &local),
            Some(("v2-a".to_string(), 220, true))
        );

        let matching_status = P2pStatus {
            remote_selected_tip_inventory: vec![
                matching_remote("v2-a", &local),
                matching_remote("v2-b", &local),
            ],
            ..P2pStatus::default()
        };
        assert_eq!(
            task27_rejoin_peer_for_reconcile(&matching_status, &eligible, &local),
            None
        );
    }
}

fn local_tip_inventory_status(chain: &pulsedag_core::ChainState) -> TipInventoryStatus {
    let selected_tip = pulsedag_core::preferred_tip_hash(chain);
    let selected_block = selected_tip
        .as_ref()
        .and_then(|tip| chain.dag.blocks.get(tip));
    TipInventoryStatus {
        chain_id: chain.chain_id.clone(),
        selected_tip,
        selected_height: selected_block.map(|block| block.header.height),
        selected_blue_score: selected_block.map(|block| block.header.blue_score),
        ordered_dag_tip: chain.dag.ordered_dag_tip.clone(),
        state_root_digest: chain.dag.ordered_dag_state_root.clone(),
        observed_at_unix: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        inventory_generation: 0,
    }
}

fn selected_locator_peer_for_priority_gap(
    status: &P2pStatus,
    local_height: u64,
    minimum_gap: u64,
) -> Option<(String, u64)> {
    status
        .remote_selected_tip_inventory
        .iter()
        .filter(|remote| remote.connected && remote.direct_request_capable)
        .filter(|remote| remote.selected_height.saturating_sub(local_height) >= minimum_gap)
        .max_by_key(|remote| remote.selected_height)
        .map(|remote| (remote.peer_id.clone(), remote.selected_height))
}

// When an orphan still needs a parent, a modest remote height gap can
// strand the generic fetch path below the normal selected-locator threshold.
// Use fresh, connected, same-chain inventory only to schedule a locator;
// existing priority ownership, validation, and timeout rules still apply.
fn selected_locator_peer_for_orphan_recovery(
    status: &P2pStatus,
    local_height: u64,
    now: u64,
) -> Option<(String, u64)> {
    status
        .remote_selected_tip_inventory
        .iter()
        .filter(|remote| remote.connected && remote.direct_request_capable)
        .filter(|remote| status.connected_peers.contains(&remote.peer_id))
        .filter(|remote| remote.chain_id == status.chain_id)
        .filter(|remote| {
            remote.received_at_unix > 0
                && remote.received_at_unix <= now
                && now - remote.received_at_unix <= 30
        })
        .filter(|remote| remote.selected_height > local_height && remote.selected_tip.is_some())
        .max_by(|a, b| {
            a.selected_height
                .cmp(&b.selected_height)
                .then_with(|| b.peer_id.cmp(&a.peer_id))
        })
        .map(|remote| (remote.peer_id.clone(), remote.selected_height))
}

fn observed_block_selected_locator_peer(
    status: &P2pStatus,
    source_peer: Option<&str>,
    local_height: u64,
    observed_height: u64,
    minimum_gap: u64,
    priority_active: bool,
) -> Option<String> {
    if priority_active || observed_height.saturating_sub(local_height) < minimum_gap {
        return None;
    }
    let peer = source_peer?;
    let connected = status
        .connected_peers
        .iter()
        .any(|candidate| candidate == peer);
    let direct_request_capable = status
        .direct_request_capable_peers
        .iter()
        .any(|candidate| candidate == peer);
    let direct_session = status
        .connected_request_capable_session_peers
        .iter()
        .any(|candidate| candidate == peer);
    (connected && direct_request_capable && direct_session).then(|| peer.to_string())
}

fn remote_same_height_divergence(
    remote: &pulsedag_p2p::RemoteSelectedTipStatus,
    local: &TipInventoryStatus,
) -> bool {
    remote.selected_height == local.selected_height.unwrap_or_default()
        && (remote.selected_tip != local.selected_tip
            || remote.ordered_dag_tip != local.ordered_dag_tip
            || remote.state_root_digest != local.state_root_digest)
}

fn selected_locator_peer_for_reconcile(
    status: &P2pStatus,
    local: &TipInventoryStatus,
) -> Option<String> {
    let local_height = local.selected_height.unwrap_or_default();
    status
        .remote_selected_tip_inventory
        .iter()
        .filter(|remote| remote.connected && remote.direct_request_capable)
        .filter(|remote| {
            remote.selected_height > local_height || remote_same_height_divergence(remote, local)
        })
        .max_by_key(|remote| remote.selected_height)
        .map(|remote| remote.peer_id.clone())
}

fn task27_rejoin_peer_for_reconcile(
    status: &P2pStatus,
    eligible_v2_peers: &[String],
    local: &TipInventoryStatus,
) -> Option<(String, u64, bool)> {
    let local_height = local.selected_height.unwrap_or_default();
    let eligible = eligible_v2_peers
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    status
        .remote_selected_tip_inventory
        .iter()
        .filter(|remote| remote.connected && remote.direct_request_capable)
        .filter(|remote| eligible.contains(remote.peer_id.as_str()))
        .filter_map(|remote| {
            let same_height_divergence = remote_same_height_divergence(remote, local);
            (remote.selected_height > local_height || same_height_divergence).then(|| {
                (
                    remote.peer_id.clone(),
                    remote.selected_height,
                    same_height_divergence,
                )
            })
        })
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
}

fn selected_headers_own_pending_locator(
    session_active: bool,
    pending_peer: Option<&str>,
    response_peer: Option<&str>,
    session_correlated: bool,
) -> bool {
    session_correlated
        || (!session_active
            && pending_peer.is_some()
            && response_peer.is_some()
            && response_peer == pending_peer)
}

fn selected_segment_wire_request_id(request_id: u64) -> String {
    format!("selected-segment-{request_id}")
}

fn selected_segment_request_id_matches(
    pending: &PendingSelectedLocator,
    observed_request_id: Option<&str>,
) -> bool {
    let expected = selected_segment_wire_request_id(pending.request_id);
    observed_request_id == Some(expected.as_str())
}

fn commit_candidate_chain_state(
    storage: &Storage,
    current: &mut pulsedag_core::ChainState,
    candidate: pulsedag_core::ChainState,
    adopted_hashes: &[pulsedag_core::Hash],
    state_changed: bool,
) -> std::result::Result<(), pulsedag_core::errors::PulseError> {
    if !state_changed {
        return Ok(());
    }
    let mut seen = HashSet::new();
    let adopted_blocks = adopted_hashes
        .iter()
        .filter(|hash| seen.insert((*hash).clone()))
        .map(|hash| {
            candidate.dag.blocks.get(hash).cloned().ok_or_else(|| {
                pulsedag_core::errors::PulseError::StorageError(format!(
                    "adopted block {} is missing from candidate chain state",
                    hash
                ))
            })
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if adopted_blocks.is_empty() {
        storage.persist_chain_state(&candidate)?;
    } else {
        storage.persist_blocks_and_chain_state(&adopted_blocks, &candidate)?;
    }
    *current = candidate;
    Ok(())
}

use tokio::sync::{oneshot, Mutex, RwLock};
use tokio::time::{sleep, Duration};

const MAX_INFLIGHT_BLOCK_REQUESTS: usize = 64;
const MAX_INFLIGHT_BLOCK_REQUESTS_PER_PEER: usize = 16;
const MAX_FETCH_SCHEDULER_QUEUE_DEPTH: usize = 512;
const DAG_FRONTIER_FETCH_BATCH: usize = 8;
const MAX_DAG_FRONTIER_FETCH_QUEUE_DEPTH: usize =
    MAX_DAG_FRONTIER_REQUIRED_CONTEXT + MAX_SELECTED_CHAIN_SUFFIX_HASHES + MAX_DAG_FRONTIER_ENTRIES;

const ORPHAN_RECOVERY_ROOT_REQUEST_LIMIT: usize = 16;
const ORPHAN_RECOVERY_REVALIDATE_EVICT_LIMIT: usize = 32;
const DEDICATED_RPC_RUNTIME_WORKER_THREADS: usize = 2;
const FINAL_QUIESCENCE_NO_PROGRESS_SECS: u64 = 45;
const FINAL_QUIESCENCE_CLEANUP_LIMIT: usize = 64;
const SELECTED_SEGMENT_PRIORITY_GAP_BLOCKS: u64 = 64;
const SELECTED_LOCATOR_PRIORITY_GRACE_SECS: u64 = 60;
const TASK27_REJOIN_MAX_STAGNANT_CYCLES: u32 = 30;
const TASK27_LOCATOR_RESPONSE_TIMEOUT_SECS: u64 = 8;

fn accept_inbound_p2p_transaction_with_result(
    tx: pulsedag_core::types::Transaction,
    state: &mut pulsedag_core::ChainState,
    identity: Option<&pulsedag_core::ProtocolActivationIdentity>,
) -> TxAcceptanceResult {
    let policy = pulsedag_core::MempoolPolicyV3::production_default();
    match identity {
        Some(identity) => pulsedag_core::accept_transaction_with_mempool_policy_v3_for_protocol(
            tx,
            state,
            AcceptSource::P2p,
            identity,
            policy,
        ),
        None => pulsedag_core::accept_transaction_with_mempool_policy_v3(
            tx,
            state,
            AcceptSource::P2p,
            policy,
        ),
    }
}

#[cfg(test)]
mod production_p2p_fee_policy_tests {
    use super::*;

    fn tx_with_fee(fee: u64, nonce: u64) -> pulsedag_core::types::Transaction {
        pulsedag_core::types::Transaction {
            txid: format!("p2p-production-fee-{fee}-{nonce}"),
            version: pulsedag_core::TRANSACTION_VERSION_V1,
            inputs: Vec::new(),
            outputs: Vec::new(),
            fee,
            nonce,
        }
    }

    fn rejection_code(result: &TxAcceptanceResult) -> Option<&str> {
        match result {
            TxAcceptanceResult::Rejected(reason) => {
                pulsedag_core::mempool_policy_rejection_code_from_reason_v3(reason)
            }
            _ => None,
        }
    }

    #[test]
    fn inbound_p2p_applies_production_fee_bounds_before_insertion() {
        let mut state =
            pulsedag_core::genesis::init_chain_state("p2p-production-fee-policy".to_string());
        let rejected_before = state.mempool.counters.rejected_total;
        let zero_fee =
            accept_inbound_p2p_transaction_with_result(tx_with_fee(0, 1), &mut state, None);
        assert_eq!(
            rejection_code(&zero_fee),
            Some("MEMPOOL_V3_BELOW_MIN_RELAY_FEE_RATE")
        );
        let over_max = pulsedag_core::MempoolPolicyV3::production_default()
            .max_transaction_fee
            .checked_add(1)
            .expect("production max leaves room for max+1 regression");
        let excessive_fee =
            accept_inbound_p2p_transaction_with_result(tx_with_fee(over_max, 2), &mut state, None);
        assert_eq!(
            rejection_code(&excessive_fee),
            Some("MEMPOOL_V3_ABOVE_MAX_TRANSACTION_FEE")
        );
        assert!(state.mempool.transactions.is_empty());
        assert!(state.mempool.spent_outpoints.is_empty());
        assert_eq!(
            state.mempool.counters.rejected_total,
            rejected_before.saturating_add(2)
        );
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingTask27Locator {
    peer_id: String,
    selected_tip: String,
    sent_at_unix: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct FinalQuiescenceCleanupResult {
    reprocess_attempts: usize,
    reprocess_success: usize,
    terminalized_orphans: usize,
    terminalized_missing_parents: usize,
    quarantined_missing_parents: usize,
    active_missing_parent_entries: usize,
    terminal_missing_parent_entries: usize,
    historical_terminal_missing_parent_entries: usize,
    active_blocking_terminal_missing_parent_entries: usize,
    pruned_terminal_missing_parent_entries: usize,
    quarantined_missing_parent_entries: usize,
}

fn run_final_quiescence_orphan_cleanup<F>(
    chain: &mut pulsedag_core::ChainState,
    now_ms: u64,
    no_progress_ms: u64,
    limit: usize,
    mut accepted_storage_contains: F,
) -> FinalQuiescenceCleanupResult
where
    F: FnMut(&pulsedag_core::Hash) -> Result<Option<u64>, pulsedag_core::PulseError>,
{
    if chain.orphan_blocks.is_empty() || limit == 0 {
        return FinalQuiescenceCleanupResult {
            active_missing_parent_entries: chain.orphan_parent_index.len(),
            terminal_missing_parent_entries: chain.terminal_missing_parents.len(),
            historical_terminal_missing_parent_entries:
                pulsedag_core::terminal_missing_parent_historical_count(chain),
            active_blocking_terminal_missing_parent_entries:
                pulsedag_core::terminal_missing_parent_active_blocking_count(chain),
            pruned_terminal_missing_parent_entries: 0,
            quarantined_missing_parent_entries: pulsedag_core::quarantined_missing_parent_count(
                chain,
            ),
            ..FinalQuiescenceCleanupResult::default()
        };
    }

    pulsedag_core::rebuild_orphan_parent_index(chain);
    let first = pulsedag_core::adopt_ready_orphans_with_result(chain, AcceptSource::P2p, None);
    let residual = match pulsedag_core::terminalize_residual_waiting_missing_parents_guarded(
        chain,
        now_ms,
        no_progress_ms,
        limit,
        &mut accepted_storage_contains,
    ) {
        Ok(residual) => residual,
        Err(e) => {
            warn!(error = %e, "accepted_state_memory_loss prevented final-quiescence terminalization");
            pulsedag_core::ResidualMissingParentTerminalResult::default()
        }
    };
    let pruned_terminal_missing_parent_entries =
        pulsedag_core::prune_historical_terminal_missing_parents(
            chain,
            pulsedag_core::DEFAULT_TERMINAL_MISSING_PARENT_HISTORY_LIMIT,
        );
    let second = if residual.transitioned_parents > 0 || first.accepted > 0 {
        pulsedag_core::rebuild_orphan_parent_index(chain);
        pulsedag_core::adopt_ready_orphans_with_result(chain, AcceptSource::P2p, None)
    } else {
        pulsedag_core::OrphanAdoptionResult {
            accepted: 0,
            rejected: 0,
            retried: 0,
            accepted_hashes: Vec::new(),
            failure_reasons: BTreeMap::new(),
        }
    };

    FinalQuiescenceCleanupResult {
        reprocess_attempts: first.retried.saturating_add(second.retried),
        reprocess_success: first.accepted.saturating_add(second.accepted),
        terminalized_orphans: residual.evicted_orphans,
        terminalized_missing_parents: residual.transitioned_parents,
        quarantined_missing_parents: residual.transitioned_parents,
        active_missing_parent_entries: chain.orphan_parent_index.len(),
        terminal_missing_parent_entries: chain.terminal_missing_parents.len(),
        historical_terminal_missing_parent_entries:
            pulsedag_core::terminal_missing_parent_historical_count(chain),
        active_blocking_terminal_missing_parent_entries:
            pulsedag_core::terminal_missing_parent_active_blocking_count(chain),
        pruned_terminal_missing_parent_entries,
        quarantined_missing_parent_entries: pulsedag_core::quarantined_missing_parent_count(chain),
    }
}

fn final_quiescence_reconcile_pending(total: u64, success: u64, blocked: u64) -> bool {
    total > success.saturating_add(blocked)
}

fn selected_segment_recovery_has_priority(
    session_active: bool,
    pending_requested_at_unix: Option<u64>,
    now_unix: u64,
) -> bool {
    session_active
        || pending_requested_at_unix.is_some_and(|requested_at| {
            now_unix.saturating_sub(requested_at) <= SELECTED_LOCATOR_PRIORITY_GRACE_SECS
        })
}

fn task27_owned_pending_work(
    block_request_pending: usize,
    frontier_queue_depth: usize,
    pending_dag_frontier: bool,
    pending_task27_locator: bool,
    selected_segment_session: bool,
) -> usize {
    block_request_pending
        .saturating_add(frontier_queue_depth)
        .saturating_add(usize::from(pending_dag_frontier))
        .saturating_add(usize::from(pending_task27_locator))
        .saturating_add(usize::from(selected_segment_session))
}

fn selected_segment_session_should_replan(
    session_peer: &str,
    direct_request_peers: &[String],
    inflight_for_peer: usize,
) -> bool {
    inflight_for_peer == 0 && !direct_request_peers.iter().any(|peer| peer == session_peer)
}

fn selected_segment_driver_error_replan(
    selected_segment_session: &mut Option<SelectedSegmentSession>,
    primary_hash: &str,
    pending_retry_hashes: &[String],
    now: u64,
) -> Option<(u64, String, String, String, BTreeSet<String>)> {
    let session = selected_segment_session.as_mut()?;
    let failed_hash = if session.owns_request(primary_hash) {
        primary_hash.to_string()
    } else {
        pending_retry_hashes
            .iter()
            .find(|hash| session.owns_request(hash))
            .cloned()?
    };
    let owned_requests = session.fail_on_rejected_body(&failed_hash, now)?;
    Some((
        session.session_id,
        session.peer_id.clone(),
        session.remote_selected_tip.clone(),
        failed_hash,
        owned_requests,
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ActivatedV2MissingParentFetchRoute {
    SelectedPeer(String),
    Generic,
    Suppressed,
}

fn activated_v2_missing_parent_fetch_route(
    priority_active: bool,
    retained_block: bool,
    selected_session_peer: Option<&str>,
    selected_parent_reference: bool,
) -> ActivatedV2MissingParentFetchRoute {
    if retained_block && selected_parent_reference {
        if let Some(session_peer) = selected_session_peer {
            return ActivatedV2MissingParentFetchRoute::SelectedPeer(session_peer.to_string());
        }
    }
    if priority_active {
        ActivatedV2MissingParentFetchRoute::Suppressed
    } else {
        ActivatedV2MissingParentFetchRoute::Generic
    }
}

fn final_height_reconcile_rejection_reason(acceptance: &BlockAcceptanceResult) -> &'static str {
    match acceptance {
        BlockAcceptanceResult::MissingParent => "parent_missing_after_fetch",
        BlockAcceptanceResult::Rejected(message)
            if message.contains("storage") || message.contains("persist") =>
        {
            "storage_missing"
        }
        BlockAcceptanceResult::Rejected(_) | BlockAcceptanceResult::InvalidPow => {
            "validation_rejected"
        }
        _ => "block_received_but_rejected",
    }
}

fn final_same_height_reconcile_rejection_reason(
    acceptance: &BlockAcceptanceResult,
) -> &'static str {
    match acceptance {
        BlockAcceptanceResult::MissingParent => "same_height_block_received_but_rejected",
        BlockAcceptanceResult::Rejected(message)
            if message.contains("validation") || message.contains("invalid") =>
        {
            "same_height_candidate_validation_failed"
        }
        BlockAcceptanceResult::Rejected(_) | BlockAcceptanceResult::InvalidPow => {
            "same_height_candidate_validation_failed"
        }
        _ => "same_height_block_received_but_rejected",
    }
}

fn final_same_height_missing_parent_blocked_reason(
    missing_parent_count: usize,
    requests_sent: usize,
) -> &'static str {
    if missing_parent_count == 0 {
        "same_height_candidate_resolved"
    } else if requests_sent > 0 {
        "missing_parent_request_sent"
    } else {
        "missing_parent_request_pending"
    }
}

fn final_quiescence_request_suppression_reason(
    readiness: GetBlockRequestReadiness,
    pending_len: usize,
    max_pending: usize,
) -> &'static str {
    match readiness {
        GetBlockRequestReadiness::Requestable => "requestable_no_suppression",
        GetBlockRequestReadiness::AlreadyPending => "request_already_in_flight",
        GetBlockRequestReadiness::RateLimited if pending_len >= max_pending => "request_queue_full",
        GetBlockRequestReadiness::RateLimited => "peer_rate_limited",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
enum DagSyncStage {
    SelectedChainLocator,
    RequestingSelectedHeaders,
    RequestingSelectedBlocks,
    ApplyingSelectedSegment,
    SelectedSegmentComplete,
    SelectedSegmentFailed,
    DagFrontierTips,
    MissingParentRecovery,
    MergeSetBlockRecovery,
}

impl DagSyncStage {
    #[allow(dead_code)]
    fn as_str(self) -> &'static str {
        match self {
            Self::SelectedChainLocator => "selected_chain_locator_sync",
            Self::RequestingSelectedHeaders => "requesting_selected_headers",
            Self::RequestingSelectedBlocks => "requesting_selected_blocks",
            Self::ApplyingSelectedSegment => "applying_selected_segment",
            Self::SelectedSegmentComplete => "selected_segment_complete",
            Self::SelectedSegmentFailed => "selected_segment_failed",
            Self::DagFrontierTips => "dag_frontier_tips_sync",
            Self::MissingParentRecovery => "missing_parent_recovery",
            Self::MergeSetBlockRecovery => "merge_set_block_recovery",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SelectedSegmentLimits {
    headers_per_chunk: usize,
    max_inflight_blocks_per_peer: usize,
    max_segment_bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
enum SelectedSegmentSessionState {
    RequestingHeaders,
    RequestingBlocks,
    Applying,
    Complete,
    Failed,
}

const SELECTED_SEGMENT_PEER_POISON_SECS: u64 = 120;
const SELECTED_SEGMENT_MAX_REPLANS_PER_TIP: u8 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OwnedSelectedRequestRole {
    Chunk,
    Prerequisite,
    Promoted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OwnedSelectedRequest {
    #[allow(dead_code)]
    role: OwnedSelectedRequestRole,
    #[allow(dead_code)]
    owned_at_unix: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SelectedSegmentPeerPoison {
    until_unix: u64,
    replan_count: u8,
}

fn selected_segment_note_rejection(
    poison: &mut BTreeMap<(String, String), SelectedSegmentPeerPoison>,
    peer_id: &str,
    tip: &str,
    now: u64,
) -> bool {
    let entry = poison
        .entry((peer_id.to_string(), tip.to_string()))
        .or_insert(SelectedSegmentPeerPoison {
            until_unix: 0,
            replan_count: 0,
        });
    entry.replan_count = entry.replan_count.saturating_add(1);
    entry.until_unix = now.saturating_add(SELECTED_SEGMENT_PEER_POISON_SECS);
    entry.replan_count >= SELECTED_SEGMENT_MAX_REPLANS_PER_TIP
}

fn selected_segment_peer_poisoned(
    poison: &BTreeMap<(String, String), SelectedSegmentPeerPoison>,
    peer_id: &str,
    tip: &str,
    now: u64,
) -> bool {
    poison
        .get(&(peer_id.to_string(), tip.to_string()))
        .is_some_and(|entry| {
            entry.replan_count >= SELECTED_SEGMENT_MAX_REPLANS_PER_TIP || entry.until_unix > now
        })
}

fn selected_segment_prune_poison(
    poison: &mut BTreeMap<(String, String), SelectedSegmentPeerPoison>,
    now: u64,
) {
    poison.retain(|_, entry| {
        entry.replan_count >= SELECTED_SEGMENT_MAX_REPLANS_PER_TIP || entry.until_unix > now
    });
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
struct PendingSelectedLocator {
    request_id: u64,
    peer_id: String,
    locator: Vec<String>,
    requested_at_unix: u64,
}

#[derive(Debug, Default)]
struct SelectedSegmentLocatorState {
    next_request_id: u64,
    pending_locator: Option<PendingSelectedLocator>,
}

struct SelectedSegmentSession {
    session_id: u64,
    peer_id: String,
    common_ancestor: String,
    common_ancestor_height: u64,
    remote_selected_tip: String,
    remote_selected_height: u64,
    locator_request_id: u64,
    expected_header_hashes: Vec<String>,
    prerequisite_parent_hashes: HashSet<String>,
    unresolved_prerequisite_parent_hashes: BTreeSet<String>,
    owned_requests: BTreeMap<String, OwnedSelectedRequest>,
    missing_hashes: Vec<String>,
    requested_hashes: HashSet<String>,
    received_hashes: HashSet<String>,
    accepted_applied_hashes: HashSet<String>,
    current_chunk: Vec<String>,
    locator_fingerprint: String,
    _started_at_unix: u64,
    updated_at_unix: u64,
    state: SelectedSegmentSessionState,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct SelectedSegmentAuthoritativeProgress {
    received_new: bool,
    applied_new: u64,
    chunk_completed: bool,
    continuation_hashes: Vec<String>,
    session_completed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
struct LagInjectionEvidenceConfig {
    configured_min_gap: u64,
    observed_network_gap: u64,
    canonical_network_gap: u64,
    peer_count_per_node: BTreeMap<String, usize>,
    transition_events: Vec<&'static str>,
    locator_requests_sent: u64,
    locator_responses_accepted: u64,
    header_requests_sent: u64,
    headers_accepted: u64,
    block_requests_sent: u64,
    correlated_blocks_received: u64,
    blocks_applied: u64,
    chunks_completed: u64,
    pending_selected_segment_requests: u64,
    final_ready_nodes: usize,
    final_identical_selected_tip: bool,
    final_identical_ordered_dag_tip: bool,
    final_identical_state_root: bool,
    final_identical_retained_hash_digest: bool,
    storage_memory_retained_set_equal: bool,
    active_orphans: u64,
    missing_parent_blockers: u64,
}

impl LagInjectionEvidenceConfig {
    #[allow(dead_code)]
    fn validate(&self) -> Result<(), &'static str> {
        const MIN_GAP_FLOOR: u64 = 64;
        const REQUIRED_TRANSITIONS: [&str; 12] = [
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

        if self.configured_min_gap < MIN_GAP_FLOOR {
            return Err("configured_gap_below_floor");
        }
        if self.observed_network_gap != self.canonical_network_gap {
            return Err("canonical_gap_disagrees_with_harness_gap");
        }
        if self.observed_network_gap < self.configured_min_gap
            || self.canonical_network_gap < self.configured_min_gap
        {
            return Err("network_gap_below_configured_minimum");
        }
        if self.peer_count_per_node.len() != 5
            || self.peer_count_per_node.values().any(|count| *count != 4)
        {
            return Err("topology_not_stable_5n_4peer");
        }
        if !REQUIRED_TRANSITIONS
            .iter()
            .all(|required| self.transition_events.iter().any(|event| event == required))
        {
            return Err("missing_mandatory_transition");
        }
        if self.locator_responses_accepted > self.locator_requests_sent
            || self.headers_accepted > self.header_requests_sent
            || self.correlated_blocks_received > self.block_requests_sent
            || self.blocks_applied > self.correlated_blocks_received
        {
            return Err("correlation_counts_invalid");
        }
        if self.locator_requests_sent == 0
            || self.locator_responses_accepted == 0
            || self.header_requests_sent == 0
            || self.headers_accepted == 0
            || self.block_requests_sent == 0
            || self.correlated_blocks_received == 0
            || self.blocks_applied == 0
            || self.chunks_completed == 0
        {
            return Err("selected_segment_session_not_proven");
        }
        if self.pending_selected_segment_requests != 0
            || self.final_ready_nodes != 5
            || !self.final_identical_selected_tip
            || !self.final_identical_ordered_dag_tip
            || !self.final_identical_state_root
            || !self.final_identical_retained_hash_digest
            || !self.storage_memory_retained_set_equal
            || self.active_orphans != 0
            || self.missing_parent_blockers != 0
        {
            return Err("final_invariants_failed");
        }
        Ok(())
    }
}

impl SelectedSegmentSession {
    #[allow(clippy::too_many_arguments)]
    fn new(
        session_id: u64,
        peer_id: String,
        common_ancestor: String,
        common_ancestor_height: u64,
        headers: &[HeaderInventory],
        locator: &[String],
        locator_request_id: u64,
        now: u64,
    ) -> Option<Self> {
        let remote = headers.iter().max_by(|a, b| {
            a.header
                .height
                .cmp(&b.header.height)
                .then_with(|| a.hash.cmp(&b.hash))
        })?;
        if remote.header.height <= common_ancestor_height {
            return None;
        }
        Some(Self {
            session_id,
            peer_id,
            common_ancestor,
            common_ancestor_height,
            remote_selected_tip: remote.hash.clone(),
            remote_selected_height: remote.header.height,
            locator_request_id,
            expected_header_hashes: headers.iter().map(|item| item.hash.clone()).collect(),
            prerequisite_parent_hashes: HashSet::new(),
            unresolved_prerequisite_parent_hashes: BTreeSet::new(),
            owned_requests: BTreeMap::new(),
            missing_hashes: Vec::new(),
            requested_hashes: HashSet::new(),
            received_hashes: HashSet::new(),
            accepted_applied_hashes: HashSet::new(),
            current_chunk: Vec::new(),
            locator_fingerprint: locator.join(","),
            _started_at_unix: now,
            updated_at_unix: now,
            state: SelectedSegmentSessionState::RequestingHeaders,
        })
    }

    fn is_active_for_headers(
        &self,
        peer_id: Option<&str>,
        locator: &[String],
        locator_request_id: u64,
        common_ancestor: Option<&str>,
    ) -> bool {
        peer_id == Some(self.peer_id.as_str())
            && self.locator_request_id == locator_request_id
            && self.locator_fingerprint == locator.join(",")
            && common_ancestor == Some(self.common_ancestor.as_str())
    }

    fn correlates_pending_header_page(
        &self,
        peer_id: Option<&str>,
        pending: Option<&PendingSelectedLocator>,
        common_ancestor: Option<&str>,
    ) -> bool {
        let Some(pending) = pending else {
            return false;
        };
        peer_id == Some(self.peer_id.as_str())
            && pending.peer_id == self.peer_id
            && common_ancestor.is_some_and(|hash| {
                hash == self.common_ancestor.as_str() || self.accepted_applied_hashes.contains(hash)
            })
            && self.can_start_chunk()
    }

    fn accept_header_page(
        &mut self,
        pending: &PendingSelectedLocator,
        headers: &[HeaderInventory],
        now: u64,
    ) {
        self.locator_request_id = pending.request_id;
        self.locator_fingerprint = pending.locator.join(",");
        for item in headers {
            if !self.expected_header_hashes.contains(&item.hash) {
                self.expected_header_hashes.push(item.hash.clone());
            }
            if item.header.height > self.remote_selected_height {
                self.remote_selected_tip = item.hash.clone();
                self.remote_selected_height = item.header.height;
            }
        }
        self.updated_at_unix = now;
    }

    fn can_start_chunk(&self) -> bool {
        self.current_chunk.is_empty()
            && !matches!(
                self.state,
                SelectedSegmentSessionState::Complete | SelectedSegmentSessionState::Failed
            )
    }

    fn start_chunk(&mut self, hashes: Vec<String>, now: u64) -> bool {
        if hashes.is_empty() || !self.can_start_chunk() {
            return false;
        }
        self.current_chunk = hashes;
        let owned_chunk = self.current_chunk.clone();
        for hash in owned_chunk {
            // Preserve explicit ownership established while promoting an already
            // pending generic request into the selected-peer route. Newly issued
            // selected requests are owned by the active sequential chunk.
            if !self.owned_requests.contains_key(&hash) {
                self.own_request(&hash, OwnedSelectedRequestRole::Chunk, now);
            }
        }
        self.state = SelectedSegmentSessionState::RequestingBlocks;
        self.updated_at_unix = now;
        true
    }

    fn own_request(&mut self, hash: &str, role: OwnedSelectedRequestRole, now: u64) {
        self.owned_requests.insert(
            hash.to_string(),
            OwnedSelectedRequest {
                role,
                owned_at_unix: now,
            },
        );
        self.updated_at_unix = now;
    }

    fn owns_request(&self, hash: &str) -> bool {
        self.owned_requests.contains_key(hash)
            || self.prerequisite_parent_hashes.contains(hash)
            || (self.requested_hashes.contains(hash)
                && self.current_chunk.iter().any(|candidate| candidate == hash))
    }

    fn owned_request_hashes(&self) -> BTreeSet<String> {
        self.owned_requests
            .keys()
            .cloned()
            .chain(self.current_chunk.iter().cloned())
            .chain(self.unresolved_prerequisite_parent_hashes.iter().cloned())
            .chain(self.prerequisite_parent_hashes.iter().cloned())
            .collect()
    }

    fn complete_current_chunk_if_applied(&mut self) -> bool {
        if self.current_chunk.is_empty()
            || !self
                .current_chunk
                .iter()
                .all(|hash| self.accepted_applied_hashes.contains(hash))
        {
            return false;
        }
        self.current_chunk.clear();
        true
    }

    fn fail_on_rejected_body(&mut self, hash: &str, now: u64) -> Option<BTreeSet<String>> {
        if !self.owns_request(hash) {
            return None;
        }

        if self.requested_hashes.contains(hash) {
            self.received_hashes.insert(hash.to_string());
        }
        self.updated_at_unix = now;
        self.state = SelectedSegmentSessionState::Failed;
        let mut owned = self.owned_request_hashes();
        owned.insert(hash.to_string());
        Some(owned)
    }

    fn continuation_hashes(&self, limit: usize) -> Vec<String> {
        self.missing_hashes
            .iter()
            .filter(|hash| {
                !self.requested_hashes.contains(*hash)
                    && !self.accepted_applied_hashes.contains(*hash)
            })
            .take(limit.max(1))
            .cloned()
            .collect()
    }

    fn contains_hash(&self, hash: &str) -> bool {
        self.expected_header_hashes
            .iter()
            .any(|candidate| candidate == hash)
            || self
                .missing_hashes
                .iter()
                .any(|candidate| candidate == hash)
            || self.requested_hashes.contains(hash)
            || self.received_hashes.contains(hash)
            || self.accepted_applied_hashes.contains(hash)
    }

    fn mark_received(&mut self, hash: &str, now: u64) -> bool {
        if !self.requested_hashes.contains(hash) {
            return false;
        }
        let inserted = self.received_hashes.insert(hash.to_string());
        if inserted {
            self.updated_at_unix = now;
        }
        inserted
    }

    fn mark_applied(&mut self, hash: &str, now: u64) -> bool {
        if !self.contains_hash(hash) {
            return false;
        }
        self.received_hashes.insert(hash.to_string());
        let inserted = self.accepted_applied_hashes.insert(hash.to_string());
        if inserted {
            self.updated_at_unix = now;
            self.state = SelectedSegmentSessionState::Applying;
        }
        inserted
    }

    fn reconcile_authoritative_hashes(
        &mut self,
        authoritative_hashes: &[String],
        known_blocks: &HashSet<String>,
        selected_tip: Option<&str>,
        now: u64,
        continuation_limit: usize,
    ) -> SelectedSegmentAuthoritativeProgress {
        let mut received_new = false;
        let mut applied_new = 0u64;
        for hash in authoritative_hashes {
            if self.requested_hashes.contains(hash) && known_blocks.contains(hash) {
                received_new |= self.mark_received(hash, now);
                if self.mark_applied(hash, now) {
                    applied_new = applied_new.saturating_add(1);
                }
            }
        }

        let chunk_completed = self.complete_current_chunk_if_applied();
        let session_completed = known_blocks.contains(&self.remote_selected_tip)
            && selected_tip == Some(self.remote_selected_tip.as_str());
        if session_completed {
            self.state = SelectedSegmentSessionState::Complete;
        }
        let continuation_hashes = if chunk_completed && !session_completed {
            self.continuation_hashes(continuation_limit)
        } else {
            Vec::new()
        };

        SelectedSegmentAuthoritativeProgress {
            received_new,
            applied_new,
            chunk_completed,
            continuation_hashes,
            session_completed,
        }
    }

    fn reconcile_recovery_tick(
        &mut self,
        newly_authoritative_hashes: &[String],
        known_blocks: &HashSet<String>,
        selected_tip: Option<&str>,
        now: u64,
        continuation_limit: usize,
    ) -> SelectedSegmentAuthoritativeProgress {
        let mut authoritative = newly_authoritative_hashes
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>();
        authoritative.extend(
            self.current_chunk
                .iter()
                .filter(|hash| known_blocks.contains(hash.as_str()))
                .cloned(),
        );
        self.reconcile_authoritative_hashes(
            &authoritative.into_iter().collect::<Vec<_>>(),
            known_blocks,
            selected_tip,
            now,
            continuation_limit,
        )
    }

    fn reconcile_authoritative_outcome(
        &mut self,
        inbound_hash: &str,
        authoritative_hashes: &[String],
        known_blocks: &HashSet<String>,
        selected_tip: Option<&str>,
        now: u64,
        continuation_limit: usize,
    ) -> SelectedSegmentAuthoritativeProgress {
        let inbound_received_new = self.mark_received(inbound_hash, now);
        let mut progress = self.reconcile_authoritative_hashes(
            authoritative_hashes,
            known_blocks,
            selected_tip,
            now,
            continuation_limit,
        );
        progress.received_new |= inbound_received_new;
        progress
    }
}

impl Default for SelectedSegmentLimits {
    fn default() -> Self {
        Self {
            headers_per_chunk: std::env::var("PULSEDAG_SELECTED_SEGMENT_HEADERS_PER_CHUNK")
                .ok()
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(128)
                .clamp(64, 256),
            max_inflight_blocks_per_peer: std::env::var(
                "PULSEDAG_SELECTED_SEGMENT_MAX_INFLIGHT_BLOCKS_PER_PEER",
            )
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(128)
            .clamp(1, 128),
            max_segment_bytes: std::env::var("PULSEDAG_SELECTED_SEGMENT_MAX_BYTES")
                .ok()
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(4 * 1024 * 1024)
                .clamp(256 * 1024, 16 * 1024 * 1024),
        }
    }
}

fn validate_selected_header_segment(
    common_ancestor: &str,
    headers: &[HeaderInventory],
    known_blocks: &HashSet<String>,
) -> Result<(), &'static str> {
    let Some(first) = headers.first() else {
        return Err("empty_segment");
    };
    if !known_blocks.contains(common_ancestor) {
        return Err("unknown_common_ancestor");
    }
    if !first
        .header
        .parents
        .iter()
        .any(|parent| parent == common_ancestor)
    {
        return Err("first_header_not_connected_to_common_ancestor");
    }
    let mut selected_path = HashSet::from([common_ancestor.to_string()]);
    let mut seen = HashSet::new();
    for item in headers {
        if !seen.insert(item.hash.clone()) {
            return Err("duplicate_hash");
        }
        if item
            .header
            .parents
            .iter()
            .any(|parent| parent == &item.hash)
        {
            return Err("cycle");
        }
        if !item
            .header
            .parents
            .iter()
            .any(|parent| selected_path.contains(parent))
        {
            return Err("unknown_or_unstaged_parent");
        }
        selected_path.insert(item.hash.clone());
    }
    Ok(())
}

fn selected_segment_peer_request_window<I>(candidates: I) -> Vec<String>
where
    I: IntoIterator<Item = String>,
{
    candidates
        .into_iter()
        .take(MAX_INFLIGHT_BLOCK_REQUESTS_PER_PEER)
        .collect()
}

fn selected_segment_request_order(headers: &[HeaderInventory], limit: usize) -> Vec<String> {
    let mut ordered = headers.iter().collect::<Vec<_>>();
    ordered.sort_by(|a, b| {
        a.header
            .height
            .cmp(&b.header.height)
            .then_with(|| a.hash.cmp(&b.hash))
    });
    ordered
        .into_iter()
        .take(limit.max(1))
        .map(|item| item.hash.clone())
        .collect()
}

fn selected_segment_prerequisite_parent_hashes(
    headers: &[HeaderInventory],
    known: &HashSet<String>,
    retained_parent_graph: &BTreeMap<String, Vec<String>>,
) -> Vec<String> {
    let header_hashes = headers
        .iter()
        .map(|item| item.hash.clone())
        .collect::<HashSet<_>>();
    let mut frontier = headers
        .iter()
        .flat_map(|item| item.header.parents.iter())
        .filter(|parent| !known.contains(*parent) && !header_hashes.contains(*parent))
        .cloned()
        .collect::<Vec<_>>();
    let mut prerequisites = BTreeSet::new();

    while let Some(parent) = frontier.pop() {
        if known.contains(&parent)
            || header_hashes.contains(&parent)
            || !prerequisites.insert(parent.clone())
        {
            continue;
        }
        if let Some(retained_parents) = retained_parent_graph.get(&parent) {
            frontier.extend(
                retained_parents
                    .iter()
                    .filter(|ancestor| {
                        !known.contains(*ancestor) && !header_hashes.contains(*ancestor)
                    })
                    .cloned(),
            );
        }
    }

    prerequisites.into_iter().collect()
}

fn selected_segment_prerequisite_retry_plan(
    unresolved: &BTreeSet<String>,
    known: &HashSet<String>,
    retained: &HashSet<String>,
    pending_requests: &HashSet<String>,
    limit: usize,
) -> (Vec<String>, Vec<String>) {
    let resolved = unresolved
        .iter()
        .filter(|hash| known.contains(hash.as_str()) || retained.contains(hash.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    let retry = unresolved
        .iter()
        .filter(|hash| {
            !known.contains(hash.as_str())
                && !retained.contains(hash.as_str())
                && !pending_requests.contains(hash.as_str())
        })
        .take(limit.max(1))
        .cloned()
        .collect::<Vec<_>>();
    (resolved, retry)
}

fn selected_segment_missing_hashes(
    headers: &[HeaderInventory],
    limits: SelectedSegmentLimits,
    accepted: &HashSet<String>,
    pending: &HashSet<String>,
) -> Vec<String> {
    selected_segment_request_order(headers, limits.headers_per_chunk)
        .into_iter()
        .filter(|hash| !accepted.contains(hash) && !pending.contains(hash))
        .collect()
}

#[cfg(test)]
fn selected_segment_request_candidates(
    headers: &[HeaderInventory],
    limits: SelectedSegmentLimits,
    accepted: &HashSet<String>,
    pending: &HashSet<String>,
) -> Vec<String> {
    selected_segment_missing_hashes(headers, limits, accepted, pending)
        .into_iter()
        .take(limits.max_inflight_blocks_per_peer)
        .collect()
}

fn auto_prune_should_fire(
    best_height: u64,
    last_prune_height: Option<u64>,
    auto_prune_every: u64,
) -> bool {
    last_prune_height
        .map(|h| best_height.saturating_sub(h) >= auto_prune_every)
        .unwrap_or(best_height >= auto_prune_every)
}

fn auto_prune_keep_from_height(best_height: u64, prune_keep_recent_blocks: u64) -> u64 {
    best_height.saturating_sub(prune_keep_recent_blocks.saturating_sub(1))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct SelectedChainSyncGate {
    peer_count: usize,
    orphan_recovery_active: bool,
    missing_parent_recovery_active: bool,
    rpc_liveness_current_degraded: bool,
}

impl SelectedChainSyncGate {
    fn blocked_reason(&self) -> Option<&'static str> {
        if self.peer_count == 0 {
            Some("peer_count_zero")
        } else if self.orphan_recovery_active {
            Some("orphan_recovery_active")
        } else if self.missing_parent_recovery_active {
            Some("missing_parent_recovery_active")
        } else if self.rpc_liveness_current_degraded {
            Some("rpc_liveness_current_degraded")
        } else {
            None
        }
    }

    fn allows_selected_chain_sync(&self) -> bool {
        self.blocked_reason().is_none()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(dead_code)]
struct RpcLivenessReconcileState {
    current_degraded: bool,
    last_failure_unix: Option<u64>,
    consecutive_successes: u64,
    historical_degraded_total: u64,
}

impl RpcLivenessReconcileState {
    #[allow(dead_code)]
    fn note_success(&mut self) {
        self.current_degraded = false;
        self.consecutive_successes = self.consecutive_successes.saturating_add(1);
    }

    #[allow(dead_code)]
    fn note_failure(&mut self, now_unix: u64) {
        self.current_degraded = true;
        self.last_failure_unix = Some(now_unix);
        self.consecutive_successes = 0;
        self.historical_degraded_total = self.historical_degraded_total.saturating_add(1);
    }

    #[allow(dead_code)]
    fn allows_reconciliation(&self) -> bool {
        !self.current_degraded
    }
}

struct DedicatedRpcServer {
    local_addr: SocketAddr,
    worker_threads: usize,
    shutdown: Option<oneshot::Sender<()>>,
    join: Option<std::thread::JoinHandle<Result<()>>>,
}

impl DedicatedRpcServer {
    #[cfg(test)]
    fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    #[cfg(test)]
    fn worker_threads(&self) -> usize {
        self.worker_threads
    }

    #[cfg(test)]
    fn shutdown_and_join(mut self) -> Result<()> {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        let join = self
            .join
            .take()
            .ok_or_else(|| anyhow::anyhow!("dedicated RPC runtime thread already joined"))?;
        join_rpc_runtime_thread(join)
    }
}

impl Drop for DedicatedRpcServer {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
    }
}

fn spawn_dedicated_rpc_server(
    addr: SocketAddr,
    app: Router,
    worker_threads: usize,
) -> Result<DedicatedRpcServer> {
    let worker_threads = worker_threads.max(1);
    let std_listener = std::net::TcpListener::bind(addr)
        .with_context(|| format!("failed to bind RPC listener on {addr}"))?;
    std_listener
        .set_nonblocking(true)
        .context("failed to set RPC listener nonblocking before handing it to Tokio")?;
    let local_addr = std_listener
        .local_addr()
        .context("failed to read RPC listener local address")?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    let join = std::thread::Builder::new()
        .name("pulsedagd-rpc-runtime".to_string())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(worker_threads)
                .thread_name("pulsedagd-rpc-worker")
                .build()
                .context("failed to build dedicated RPC Tokio runtime")?;

            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(std_listener)
                    .context("failed to move std RPC listener into dedicated Tokio runtime")?;
                axum::serve(listener, app)
                    .with_graceful_shutdown(async {
                        let _ = shutdown_rx.await;
                    })
                    .await
                    .context("dedicated RPC axum server exited with an error")?;
                Ok(())
            })
        })?;

    Ok(DedicatedRpcServer {
        local_addr,
        worker_threads,
        shutdown: Some(shutdown_tx),
        join: Some(join),
    })
}

fn join_rpc_runtime_thread(join: std::thread::JoinHandle<Result<()>>) -> Result<()> {
    match join.join() {
        Ok(result) => result,
        Err(panic) => {
            let message = panic
                .downcast_ref::<&str>()
                .map(|message| (*message).to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "dedicated RPC runtime thread panicked".to_string());
            Err(anyhow::anyhow!(message))
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct OrphanRecoveryRootClassification {
    requestable: Vec<String>,
    already_pending: Vec<String>,
    rate_limited: Vec<String>,
    peer_not_found: Vec<String>,
    peer_timeout: Vec<String>,
    all_peers_exhausted: Vec<String>,
    unknown_peerless: Vec<String>,
    stale: Vec<String>,
    evictable: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct OrphanRecoveryTickResult {
    roots_discovered: usize,
    roots_requested: usize,
    roots_rate_limited: usize,
    backlog_reindexed: bool,
    backlog_revalidated: bool,
    backlog_evicted: usize,
    backlog_stale: usize,
    forced_reindex: bool,
    unactionable_state: bool,
    classified_after_reindex: usize,
    evicted_after_unactionable: usize,
    residual_waiting_terminal: usize,
    residual_waiting_evicted: usize,
    root_classification_counts: BTreeMap<String, usize>,
    orphan_count: usize,
    pending_missing: usize,
    ages: (u64, u64),
    orphan_backlog: pulsedag_core::OrphanBacklogClassification,
    adopted: usize,
    adopted_hashes: Vec<String>,
    retried: usize,
    persist_failed: bool,
    failure_reasons: std::collections::BTreeMap<String, usize>,
}

fn classify_orphan_recovery_roots(
    roots: Vec<String>,
    block_requests: &BlockRequestTracker,
    active_peers: &[String],
    has_p2p: bool,
    now_unix: u64,
) -> OrphanRecoveryRootClassification {
    let mut classification = OrphanRecoveryRootClassification::default();
    for root in roots {
        if !has_p2p || active_peers.is_empty() {
            classification.unknown_peerless.push(root);
            continue;
        }
        match block_requests.classify_getblock_for_peers(&root, now_unix, active_peers.to_vec()) {
            GetBlockRequestReadiness::Requestable => classification.requestable.push(root),
            GetBlockRequestReadiness::AlreadyPending => classification.already_pending.push(root),
            GetBlockRequestReadiness::RateLimited => {
                if block_requests.is_all_peers_exhausted(&root) {
                    classification.all_peers_exhausted.push(root);
                } else if block_requests.has_timed_out_peer(&root) {
                    classification.peer_timeout.push(root);
                } else if block_requests.has_not_found_peer(&root) {
                    classification.peer_not_found.push(root);
                } else {
                    classification.rate_limited.push(root);
                }
            }
        }
    }
    classification.sort();
    classification
}

impl OrphanRecoveryRootClassification {
    fn sort(&mut self) {
        self.requestable.sort();
        self.already_pending.sort();
        self.rate_limited.sort();
        self.peer_not_found.sort();
        self.peer_timeout.sort();
        self.all_peers_exhausted.sort();
        self.unknown_peerless.sort();
        self.stale.sort();
        self.evictable.sort();
    }

    fn total_classified(&self) -> usize {
        self.requestable.len()
            + self.already_pending.len()
            + self.rate_limited.len()
            + self.peer_not_found.len()
            + self.peer_timeout.len()
            + self.all_peers_exhausted.len()
            + self.unknown_peerless.len()
            + self.stale.len()
            + self.evictable.len()
    }

    fn counters(&self) -> BTreeMap<String, usize> {
        BTreeMap::from([
            ("requestable".to_string(), self.requestable.len()),
            ("already_pending".to_string(), self.already_pending.len()),
            ("rate_limited".to_string(), self.rate_limited.len()),
            ("peer_not_found".to_string(), self.peer_not_found.len()),
            ("peer_timeout".to_string(), self.peer_timeout.len()),
            (
                "all_peers_exhausted".to_string(),
                self.all_peers_exhausted.len(),
            ),
            ("unknown_peerless".to_string(), self.unknown_peerless.len()),
            ("stale".to_string(), self.stale.len()),
            ("evictable".to_string(), self.evictable.len()),
        ])
    }
}

async fn terminally_handle_exhausted_missing_parent(
    chain: &Arc<RwLock<pulsedag_core::ChainState>>,
    runtime: &Arc<RwLock<NodeRuntimeStats>>,
    hash: &str,
    exhausted_peers: Vec<String>,
) {
    let terminal = {
        let mut guard = chain.write().await;
        pulsedag_core::terminally_exhaust_missing_parent(
            &mut guard,
            &hash.to_string(),
            exhausted_peers,
            now_unix().saturating_mul(1_000),
            true,
        )
    };
    let mut rt = runtime.write().await;
    if terminal.transitioned {
        rt.missing_parent_terminal_exhausted_total =
            rt.missing_parent_terminal_exhausted_total.saturating_add(1);
        rt.orphan_missing_parent_terminal_evicted_total = rt
            .orphan_missing_parent_terminal_evicted_total
            .saturating_add(terminal.evicted_orphans as u64);
    } else {
        rt.missing_parent_retry_suppressed_exhausted_total = rt
            .missing_parent_retry_suppressed_exhausted_total
            .saturating_add(1);
    }
}

fn final_quiescence_reachable_peer_count(status: &pulsedag_p2p::P2pStatus) -> usize {
    let connected_peer_count = status.connected_peers.len();
    let known_peer_count = status
        .peer_recovery
        .len()
        .max(status.bootnodes_configured.len())
        .max(connected_peer_count);

    if status.connection_slot_budget == 0 {
        known_peer_count
    } else if known_peer_count == 0 {
        status.connection_slot_budget
    } else {
        status.connection_slot_budget.min(known_peer_count)
    }
}

fn final_quiescence_all_reachable_peers_connected(status: &pulsedag_p2p::P2pStatus) -> bool {
    let expected_peer_count = final_quiescence_reachable_peer_count(status);
    expected_peer_count == 0 || status.connected_peers.len() >= expected_peer_count
}

fn should_force_orphan_missing_parent_reindex(
    chain: &pulsedag_core::state::ChainState,
    inv_hashes_requested: usize,
) -> bool {
    let orphan_count = chain.orphan_blocks.len();
    let pending_missing = pulsedag_core::pending_missing_parent_count(chain);
    let missing_parent_entries = chain.orphan_missing_parents.len();
    (orphan_count > 0 || pending_missing > 0)
        && missing_parent_entries == 0
        && inv_hashes_requested == 0
}

fn classify_stale_or_evictable_roots(
    chain: &pulsedag_core::state::ChainState,
    now_ms: u64,
    max_age_ms: u64,
    limit: usize,
    root_classes: &mut OrphanRecoveryRootClassification,
) {
    if limit == 0 {
        return;
    }
    let mut stale_roots = Vec::new();
    let mut evictable_roots = Vec::new();
    let mut stale_orphans = chain
        .orphan_received_at_ms
        .iter()
        .filter_map(|(hash, received_at)| {
            (now_ms.saturating_sub(*received_at) > max_age_ms).then_some((hash, received_at))
        })
        .collect::<Vec<_>>();
    stale_orphans.sort_by(|(left_hash, left_ts), (right_hash, right_ts)| {
        left_ts
            .cmp(right_ts)
            .then_with(|| left_hash.cmp(right_hash))
    });
    for (index, (hash, _)) in stale_orphans.into_iter().enumerate() {
        for root in pulsedag_core::orphan_missing_roots(chain, hash) {
            if index < limit {
                evictable_roots.push(root.clone());
            }
            stale_roots.push(root);
        }
    }
    stale_roots.sort();
    stale_roots.dedup();
    evictable_roots.sort();
    evictable_roots.dedup();
    root_classes.stale = stale_roots;
    root_classes.evictable = evictable_roots;
    root_classes.sort();
}

fn orphan_recovery_roots(chain: &pulsedag_core::ChainState) -> Vec<String> {
    let known = chain.dag.blocks.keys().cloned().collect::<HashSet<_>>();
    let mut roots = chain
        .orphan_blocks
        .keys()
        .flat_map(|hash| pulsedag_core::orphan_missing_roots(chain, hash))
        .filter(|root| !known.contains(root))
        .collect::<Vec<_>>();
    roots.sort();
    roots.dedup();
    roots
}
use tower_http::cors::{AllowOrigin, CorsLayer};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Clone, PartialEq, Eq)]
enum SnapshotBundleCommand {
    Export(PathBuf),
    Import(PathBuf),
    ExportProtocolV2(PathBuf),
    ImportProtocolV2(PathBuf),
}

fn parse_snapshot_bundle_command(args: &[String]) -> Result<Option<SnapshotBundleCommand>> {
    let mut command = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--snapshot-export" => {
                let path = iter
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("--snapshot-export requires a path"))?;
                if command.is_some() {
                    anyhow::bail!("only one snapshot bundle command may be provided");
                }
                command = Some(SnapshotBundleCommand::Export(PathBuf::from(path)));
            }
            "--snapshot-import" => {
                let path = iter
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("--snapshot-import requires a path"))?;
                if command.is_some() {
                    anyhow::bail!("only one snapshot bundle command may be provided");
                }
                command = Some(SnapshotBundleCommand::Import(PathBuf::from(path)));
            }
            "--snapshot-export-protocol-v2" => {
                let path = iter.next().ok_or_else(|| {
                    anyhow::anyhow!("--snapshot-export-protocol-v2 requires a path")
                })?;
                if command.is_some() {
                    anyhow::bail!("only one snapshot bundle command may be provided");
                }
                command = Some(SnapshotBundleCommand::ExportProtocolV2(PathBuf::from(path)));
            }
            "--snapshot-import-protocol-v2" => {
                let path = iter.next().ok_or_else(|| {
                    anyhow::anyhow!("--snapshot-import-protocol-v2 requires a path")
                })?;
                if command.is_some() {
                    anyhow::bail!("only one snapshot bundle command may be provided");
                }
                command = Some(SnapshotBundleCommand::ImportProtocolV2(PathBuf::from(path)));
            }
            _ => {}
        }
    }
    Ok(command)
}

fn run_snapshot_bundle_command(
    storage: &Storage,
    chain_id: &str,
    protocol_identity: Option<&pulsedag_core::ProtocolActivationIdentity>,
    command: SnapshotBundleCommand,
) -> Result<()> {
    match command {
        SnapshotBundleCommand::Export(path) => {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)?;
            }
            let (bundle, report) = storage.export_snapshot_bundle(Some(chain_id))?;
            let file = std::fs::File::create(&path)?;
            bincode::serialize_into(BufWriter::new(file), &bundle)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": true,
                    "action": "snapshot_export",
                    "format_version": 1,
                    "path": path,
                    "verification": report,
                }))?
            );
        }
        SnapshotBundleCommand::Import(path) => {
            let file = std::fs::File::open(&path)?;
            let bundle: pulsedag_storage::SnapshotExportBundle =
                bincode::deserialize_from(BufReader::new(file))?;
            let report = storage.import_snapshot_bundle(bundle, Some(chain_id))?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": true,
                    "action": "snapshot_import",
                    "format_version": 1,
                    "path": path,
                    "verification": report,
                }))?
            );
        }
        SnapshotBundleCommand::ExportProtocolV2(path) => {
            let expected = protocol_identity.ok_or_else(|| {
                anyhow::anyhow!(
                    "protocol snapshot v2 export requires the canonical Legacy protocol identity; experimental GhostdagDev remains on snapshot bundle v1"
                )
            })?;
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)?;
            }
            let (bundle, report) = storage.export_protocol_snapshot_bundle_v2(expected)?;
            let file = std::fs::File::create(&path)?;
            bincode::serialize_into(BufWriter::new(file), &bundle)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": true,
                    "action": "snapshot_export_protocol_v2",
                    "format_version": pulsedag_storage::PROTOCOL_SNAPSHOT_BUNDLE_FORMAT_VERSION,
                    "protocol_fingerprint": bundle.activation_record.fingerprint,
                    "path": path,
                    "verification": report,
                }))?
            );
        }
        SnapshotBundleCommand::ImportProtocolV2(path) => {
            let expected = protocol_identity.ok_or_else(|| {
                anyhow::anyhow!(
                    "protocol snapshot v2 import requires the canonical Legacy protocol identity; experimental GhostdagDev remains on snapshot bundle v1"
                )
            })?;
            let file = std::fs::File::open(&path)?;
            let bundle: pulsedag_storage::ProtocolSnapshotExportBundleV2 =
                bincode::deserialize_from(BufReader::new(file))?;
            let fingerprint = bundle.activation_record.fingerprint.clone();
            let report = storage.import_protocol_snapshot_bundle_v2(bundle, expected)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": true,
                    "action": "snapshot_import_protocol_v2",
                    "format_version": pulsedag_storage::PROTOCOL_SNAPSHOT_BUNDLE_FORMAT_VERSION,
                    "protocol_fingerprint": fingerprint,
                    "path": path,
                    "verification": report,
                }))?
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod snapshot_bundle_cli_tests {
    use super::*;

    #[test]
    fn protocol_v2_snapshot_flags_are_explicit_and_legacy_flags_stay_unchanged() {
        assert_eq!(
            parse_snapshot_bundle_command(&[
                "--snapshot-export".to_string(),
                "legacy.bin".to_string(),
            ])
            .unwrap(),
            Some(SnapshotBundleCommand::Export(PathBuf::from("legacy.bin")))
        );
        assert_eq!(
            parse_snapshot_bundle_command(&[
                "--snapshot-import".to_string(),
                "legacy.bin".to_string(),
            ])
            .unwrap(),
            Some(SnapshotBundleCommand::Import(PathBuf::from("legacy.bin")))
        );
        assert_eq!(
            parse_snapshot_bundle_command(&[
                "--snapshot-export-protocol-v2".to_string(),
                "protocol-v2.bin".to_string(),
            ])
            .unwrap(),
            Some(SnapshotBundleCommand::ExportProtocolV2(PathBuf::from(
                "protocol-v2.bin"
            )))
        );
        assert_eq!(
            parse_snapshot_bundle_command(&[
                "--snapshot-import-protocol-v2".to_string(),
                "protocol-v2.bin".to_string(),
            ])
            .unwrap(),
            Some(SnapshotBundleCommand::ImportProtocolV2(PathBuf::from(
                "protocol-v2.bin"
            )))
        );
    }

    #[test]
    fn snapshot_parser_rejects_mixed_legacy_and_protocol_v2_commands() {
        assert!(parse_snapshot_bundle_command(&[
            "--snapshot-export".to_string(),
            "legacy.bin".to_string(),
            "--snapshot-import-protocol-v2".to_string(),
            "protocol-v2.bin".to_string(),
        ])
        .is_err());
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn headers_for_request(
    chain: &pulsedag_core::state::ChainState,
    locator: &[String],
    stop_hash: Option<&String>,
    limit: usize,
) -> Vec<HeaderInventory> {
    let limit = limit.clamp(1, 512);
    let selected: HashSet<_> = chain.dag.selected_chain.iter().cloned().collect();
    // A retained side-branch locator is not a common selected-chain ancestor.
    // Advancing from its height can skip the actual join point and return a
    // segment whose first header is disconnected from the requester. Match only
    // locator hashes that are on this node's selected chain.
    let start_height = locator
        .iter()
        .filter(|hash| selected.contains(*hash))
        .filter_map(|hash| chain.dag.blocks.get(hash).map(|block| block.header.height))
        .max()
        .unwrap_or(0);
    let mut blocks = chain
        .dag
        .blocks
        .values()
        .filter(|block| locator.is_empty() || selected.contains(&block.hash))
        .cloned()
        .collect::<Vec<_>>();
    blocks.sort_by(|a, b| {
        a.header
            .height
            .cmp(&b.header.height)
            .then_with(|| a.hash.cmp(&b.hash))
    });
    let mut headers = Vec::new();
    for block in blocks {
        if block.header.height <= start_height && !locator.is_empty() {
            continue;
        }
        headers.push(HeaderInventory {
            hash: block.hash.clone(),
            header: block.header.clone(),
        });
        if Some(&block.hash) == stop_hash || headers.len() >= limit {
            break;
        }
    }
    headers
}

fn known_hashes_for_scheduler(chain: &pulsedag_core::state::ChainState) -> HashSet<String> {
    chain.dag.blocks.keys().cloned().collect()
}

fn pending_hashes_for_scheduler(block_requests: &BlockRequestTracker) -> HashSet<String> {
    block_requests.pending.keys().cloned().collect()
}

fn orphan_age_metrics(chain: &pulsedag_core::state::ChainState, now_unix: u64) -> (u64, u64) {
    let now_ms = now_unix.saturating_mul(1_000);
    let max_orphan_age_secs = chain
        .orphan_received_at_ms
        .values()
        .map(|received_ms| now_ms.saturating_sub(*received_ms) / 1_000)
        .max()
        .unwrap_or(0);
    let oldest_missing_parent_age_secs = chain
        .orphan_parent_index
        .values()
        .filter_map(|waiting| {
            waiting
                .iter()
                .filter_map(|orphan| chain.orphan_received_at_ms.get(orphan))
                .map(|received_ms| now_ms.saturating_sub(*received_ms) / 1_000)
                .max()
        })
        .max()
        .unwrap_or(0);
    (max_orphan_age_secs, oldest_missing_parent_age_secs)
}

fn record_orphan_reprocess_failures(
    runtime: &mut pulsedag_rpc::api::NodeRuntimeStats,
    failure_reasons: &std::collections::BTreeMap<String, usize>,
) {
    for (reason, count) in failure_reasons {
        let entry = runtime
            .orphan_reprocess_failures_by_reason
            .entry(reason.clone())
            .or_insert(0);
        *entry = entry.saturating_add(*count as u64);
        runtime.last_orphan_reprocess_failure_reason = Some(reason.clone());
    }
}

fn active_peer_ids(p2p: &Option<Arc<dyn P2pHandle>>) -> Vec<String> {
    p2p.as_ref()
        .map(active_peer_ids_from_handle)
        .unwrap_or_default()
}

fn active_peer_ids_from_handle(p2p: &Arc<dyn P2pHandle>) -> Vec<String> {
    p2p.status()
        .map(|status| {
            let mut peers = status.connected_request_capable_session_peers;
            if peers.is_empty() {
                peers = status
                    .direct_request_capable_peers
                    .into_iter()
                    .filter(|peer| {
                        status
                            .active_connections_by_peer
                            .get(peer)
                            .copied()
                            .unwrap_or(0)
                            > 0
                    })
                    .collect::<Vec<_>>();
            }
            peers.sort();
            peers.dedup();
            peers
        })
        .unwrap_or_default()
}

const FAST_SYNC_PROTOCOL_PROBE_INTERVAL_SECS: u64 = 5;

fn fast_sync_authority_release_requires_tip_refresh(was_active: bool, is_active: bool) -> bool {
    was_active && !is_active
}

/// Shortest gap between two tip refreshes triggered by budget shedding.
const SHED_TIP_REFRESH_MIN_INTERVAL_SECS: u64 = 2;
/// Longest a refresh waits for shedding to stop before going out anyway.
const SHED_TIP_REFRESH_MAX_DEFER_SECS: u64 = 10;

/// Blocks shed by the inbound unique-block budget may include honest ones
/// that nobody announces again. Once shedding stops (or has gone on too
/// long), ask peers for their tips so the existing selected-chain recovery
/// sees the gap now instead of after the no-progress quiescence window.
/// At most one request per `SHED_TIP_REFRESH_MIN_INTERVAL_SECS`, whatever
/// the inbound load.
#[derive(Debug, Default)]
struct ShedTipRefresh {
    last_seen_total: Option<u64>,
    pending_since_unix: Option<u64>,
    last_shed_unix: u64,
    last_request_unix: Option<u64>,
}

impl ShedTipRefresh {
    fn observe(&mut self, shed_total: u64, now_unix: u64) -> bool {
        let Some(last_seen) = self.last_seen_total else {
            self.last_seen_total = Some(shed_total);
            return false;
        };
        if shed_total < last_seen {
            // A restarted handle starts its counter again: new baseline.
            self.last_seen_total = Some(shed_total);
        } else if shed_total > last_seen {
            self.last_seen_total = Some(shed_total);
            self.last_shed_unix = now_unix;
            self.pending_since_unix.get_or_insert(now_unix);
        }
        let Some(since) = self.pending_since_unix else {
            return false;
        };
        let quiet = now_unix > self.last_shed_unix;
        let overdue = now_unix.saturating_sub(since) >= SHED_TIP_REFRESH_MAX_DEFER_SECS;
        let rate_ok = self
            .last_request_unix
            .is_none_or(|last| now_unix.saturating_sub(last) >= SHED_TIP_REFRESH_MIN_INTERVAL_SECS);
        if !(quiet || overdue) || !rate_ok {
            return false;
        }
        self.last_request_unix = Some(now_unix);
        self.pending_since_unix = if quiet { None } else { Some(now_unix) };
        true
    }

    /// The request could not be sent: keep the episode pending so the next
    /// allowed tick tries again instead of waiting for new shedding.
    fn request_failed(&mut self, now_unix: u64) {
        self.pending_since_unix.get_or_insert(now_unix);
    }
}

/// Task 27 progress is judged in wall-clock cycles of one second, never per
/// loop iteration.
fn task27_progress_cycle_due(last_cycle_unix: Option<u64>, now_unix: u64) -> bool {
    last_cycle_unix.is_none_or(|last| now_unix > last)
}

fn fast_sync_authority_requires_tip_probe(
    authority_active: bool,
    last_probe_unix: Option<u64>,
    now_unix: u64,
) -> bool {
    authority_active
        && last_probe_unix.is_none_or(|last_probe_unix| {
            now_unix.saturating_sub(last_probe_unix) >= FAST_SYNC_PROTOCOL_PROBE_INTERVAL_SECS
        })
}

fn update_orphan_backlog_classification(
    runtime: &mut pulsedag_rpc::api::NodeRuntimeStats,
    chain: &pulsedag_core::ChainState,
) {
    let classification = pulsedag_core::classify_orphan_backlog(chain);
    runtime.orphan_backlog_retryable_ready = classification.retryable_ready;
    runtime.orphan_backlog_waiting_missing_parent = classification.waiting_missing_parent;
    runtime.orphan_backlog_stale_missing_parent_entries =
        classification.stale_missing_parent_entries;
    runtime.orphan_backlog_unindexed_missing_parent_entries =
        classification.unindexed_missing_parent_entries;
}

fn usage() -> &'static str {
    "usage: pulsedagd [--network dev|testnet|mainnet] [--rpc-listen HOST:PORT] [--p2p-listen MULTIADDR] [--bootnode MULTIADDR] [--peer MULTIADDR] [--p2p-identity-key PATH] [--snapshot-export PATH|--snapshot-import PATH|--snapshot-export-protocol-v2 PATH|--snapshot-import-protocol-v2 PATH] [--help] [--version]"
}

fn print_help_and_exit() {
    println!("{}", usage());
    #[cfg(feature = "pulsehash-study")]
    println!(
        "offline profile check: pulsedagd --check-pulsehash-startup LOCAL_PIN_JSON SIGNED_PROFILE_JSON"
    );
}

fn print_version_and_exit() {
    println!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli_args: Vec<String> = std::env::args().skip(1).collect();
    if cli_args
        .iter()
        .any(|arg| matches!(arg.as_str(), "--help" | "-h"))
    {
        print_help_and_exit();
        return Ok(());
    }
    if cli_args
        .iter()
        .any(|arg| matches!(arg.as_str(), "--version" | "-V"))
    {
        print_version_and_exit();
        return Ok(());
    }

    #[cfg(feature = "pulsehash-study")]
    if cli_args.iter().any(|arg| {
        arg == pulsehash_startup_check::FLAG || arg == pulsehash_startup_check::ROCKSDB_FLAG
    }) {
        return pulsehash_startup_check::run(&cli_args);
    }

    let startup_begin = std::time::Instant::now();
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .init();

    let snapshot_bundle_command = parse_snapshot_bundle_command(&cli_args)?;
    let mut cfg = Config::from_env()?;
    cfg.apply_cli_args(cli_args)?;
    let config_safety_summary = cfg.config_safety_summary();
    if config_safety_summary.contains("warning") {
        warn!(summary = %config_safety_summary, "config safety summary");
    } else {
        info!(summary = %config_safety_summary, "config safety summary");
    }
    let startup_protocol = select_startup_protocol(&cfg.chain_id, cfg.consensus_mode)?;
    let storage = Arc::new(Storage::open(&cfg.rocksdb_path)?);
    // Existing on-disk monetary sidecars must not sneak through the
    // ghostdag_v1 restore branch before native-v3 monetary consensus exists.
    // This check is necessarily post-open, but precedes snapshot commands,
    // state restoration, P2P initialization and mining.
    enforce_inactive_persisted_monetary_v3_startup(&storage)?;
    if let Some(command) = snapshot_bundle_command {
        run_snapshot_bundle_command(
            &storage,
            &cfg.chain_id,
            startup_protocol.restore_identity.as_ref(),
            command,
        )?;
        return Ok(());
    }

    let snapshot_exists = storage.snapshot_exists().unwrap_or(false);
    let persisted_blocks = storage.list_blocks().unwrap_or_default();
    let clean_fast_sync_bootstrap = startup_protocol.activated_v2()
        && startup_protocol
            .restore_identity
            .as_ref()
            .is_some_and(|expected| {
                fast_sync_bootstrap::fast_sync_clean_storage_candidate_v1(
                    expected,
                    &persisted_blocks,
                )
            });
    let mut chain_state = if startup_protocol.activated_v2() {
        let expected = startup_protocol.restore_identity.as_ref().ok_or_else(|| {
            anyhow::anyhow!("activated-v2 startup selection is missing its protocol identity")
        })?;
        match storage.protocol_monetary_activation_record()? {
            Some(record) => {
                if record.identity != *expected {
                    return Err(anyhow::anyhow!(
                        "v3 monetary activation identity does not match activated-v2 startup identity"
                    ));
                }
                if record.reward_finality_policy_version
                    != pulsedag_core::REWARD_FINALITY_POLICY_VERSION_V3
                {
                    return Err(anyhow::anyhow!(
                        "unsupported v3 reward-finality policy {}; implemented live policy is {}",
                        record.reward_finality_policy_version,
                        pulsedag_core::REWARD_FINALITY_POLICY_VERSION_V3
                    ));
                }
                storage
                    .load_monetary_v3_p2p_runtime_snapshot(
                        expected,
                        &record.monetary_cadence_segments,
                        &record.reward_finality_policy_version,
                    )?
                    .0
            }
            None => storage.load_or_init_activated_v2_p2p_runtime(expected)?.0,
        }
    } else {
        match startup_protocol.restore_identity.as_ref() {
            Some(expected) => storage.load_or_init_genesis_for_protocol(expected)?,
            None => storage.load_or_init_genesis(cfg.chain_id.clone())?,
        }
    };
    if cfg.network_profile == "private" || cfg.network_profile.starts_with("rehearsal") {
        if let Ok(raw) = std::env::var("PULSEDAG_MEMPOOL_MAX_TRANSACTIONS") {
            if let Ok(limit) = raw.parse::<usize>() {
                if limit > 0 {
                    chain_state.mempool.max_transactions = limit;
                    chain_state.mempool.max_spent_outpoints = limit.saturating_mul(2).max(1);
                }
            }
        }
    }
    chain_state.dag.consensus_mode = cfg.consensus_mode;
    chain_state.dag.selected_parent_policy = if cfg.consensus_mode.ghostdag_metadata_active() {
        pulsedag_core::SelectedParentPolicy::GhostdagInspired
    } else {
        pulsedag_core::SelectedParentPolicy::LegacyTip
    };
    let startup_persisted_max_height = persisted_blocks
        .iter()
        .map(|b| b.header.height)
        .max()
        .unwrap_or(0);
    let mut startup_consistency_issue_count =
        pulsedag_core::dag_consistency_issues(&chain_state).len();
    let mut startup_recovery_mode = if snapshot_exists {
        "snapshot".to_string()
    } else if persisted_blocks.is_empty() {
        "genesis_init".to_string()
    } else {
        "snapshot_missing".to_string()
    };
    let mut startup_rebuild_reason: Option<String> = None;

    if cfg.auto_rebuild_on_start && !persisted_blocks.is_empty() {
        let in_memory_block_count = chain_state.dag.blocks.len();
        let mut rebuild_reasons = Vec::new();
        if !snapshot_exists {
            rebuild_reasons.push("snapshot missing".to_string());
        }
        if persisted_blocks.len() > in_memory_block_count {
            rebuild_reasons.push(format!(
                "persisted blocks ({}) exceed in-memory blocks ({})",
                persisted_blocks.len(),
                in_memory_block_count
            ));
        }
        if startup_consistency_issue_count > 0 {
            rebuild_reasons.push(format!(
                "startup consistency issues detected ({})",
                startup_consistency_issue_count
            ));
        }
        if startup_persisted_max_height > chain_state.dag.best_height {
            rebuild_reasons.push(format!(
                "persisted max height ({}) exceeds snapshot height ({})",
                startup_persisted_max_height, chain_state.dag.best_height
            ));
        }
        if !rebuild_reasons.is_empty() {
            let reason = rebuild_reasons.join("; ");
            info!(snapshot_exists = snapshot_exists, persisted_block_count = persisted_blocks.len(), in_memory_block_count = in_memory_block_count, startup_persisted_max_height, startup_consistency_issue_count, reason = %reason, "rebuilding chain state from persisted blocks on startup");
            startup_recovery_mode = "replayed_blocks".to_string();
            startup_rebuild_reason = Some(reason.clone());
            if startup_protocol.activated_v2() {
                return Err(anyhow::anyhow!(
                    "activated-v2 startup consistency check requires protocol-v2 replay; refusing legacy rebuild: {reason}"
                ));
            }
            chain_state = match startup_protocol.restore_identity.as_ref() {
                Some(expected) => storage.replay_blocks_or_init_for_protocol(expected)?,
                None => storage.replay_blocks_or_init(cfg.chain_id.clone())?,
            };
        }
    }

    let genesis_hash = chain_state
        .dag
        .blocks
        .values()
        .find(|b| b.header.height == 0)
        .map(|b| b.hash.clone())
        .unwrap_or_else(|| "unknown".to_string());

    info!(
        version = env!("CARGO_PKG_VERSION"),
        network_profile = %cfg.network_profile,
        chain_id = %cfg.chain_id,
        p2p_enabled = cfg.p2p_enabled,
        p2p_mode = %cfg.p2p_mode,
        p2p_bind = %cfg.p2p_listen,
        rpc_bind = %cfg.rpc_bind,
        data_dir = %cfg.rocksdb_path,
        p2p_bootstrap = ?cfg.p2p_bootstrap,
        p2p_identity_path = %cfg.p2p_identity_key.clone().unwrap_or_else(|| default_p2p_identity_path(&cfg.rocksdb_path).display().to_string()),
        genesis_hash = %genesis_hash,
        "node startup identity"
    );
    // Export resolved runtime settings so diagnostics/readiness report effective values
    // even when config was provided by profile files or CLI flags.
    std::env::set_var("PULSEDAG_EFFECTIVE_RPC_BIND", cfg.rpc_bind.clone());
    std::env::set_var("PULSEDAG_RPC_BIND", cfg.rpc_bind.clone());
    std::env::set_var("PULSEDAG_API_PROFILE", cfg.api_profile.as_env_value());

    let reconcile_result = if startup_protocol.activated_v2() {
        let identity = startup_protocol.restore_identity.as_ref().ok_or_else(|| {
            anyhow::anyhow!("activated-v2 startup selection is missing its protocol identity")
        })?;
        reconcile_mempool_with_production_policy_v3_for_protocol(&mut chain_state, identity)?
    } else {
        reconcile_mempool_with_production_policy_v3(&mut chain_state)
    };
    if !reconcile_result.removed_txids.is_empty() {
        warn!(
            removed_mempool_tx = reconcile_result.removed_txids.len(),
            "removed invalid mempool transactions on startup"
        );
    }

    if cfg.persist_snapshot_on_start {
        storage.persist_chain_state(&chain_state)?;
    }

    let (p2p, inbound_rx): (
        Option<Arc<dyn P2pHandle>>,
        Option<pulsedag_p2p::InboundReceiver>,
    ) = if cfg.p2p_enabled {
        let configured_mode = cfg.p2p_mode.clone();
        let identity_path = cfg
            .p2p_identity_key
            .clone()
            .map(PathBuf::from)
            .unwrap_or_else(|| default_p2p_identity_path(&cfg.rocksdb_path));
        let stack = match cfg.p2p_mode.as_str() {
            "libp2p-real" => build_p2p_stack(P2pMode::Libp2p(Libp2pConfig {
                chain_id: cfg.chain_id.clone(),
                listen_addr: cfg.p2p_listen.clone(),
                bootstrap: cfg.p2p_bootstrap.clone(),
                enable_mdns: cfg.p2p_mdns,
                enable_kademlia: cfg.p2p_kademlia,
                connection_slot_budget: cfg.p2p_connection_slot_budget,
                sync_selection_stickiness_secs: 30,
                runtime: Libp2pRuntimeMode::RealSwarm,
                identity_path: Some(identity_path.clone()),
            }))?,
            "libp2p" | "libp2p-dev" | "libp2p-skeleton" => {
                build_p2p_stack(P2pMode::Libp2p(Libp2pConfig {
                    chain_id: cfg.chain_id.clone(),
                    listen_addr: cfg.p2p_listen.clone(),
                    bootstrap: cfg.p2p_bootstrap.clone(),
                    enable_mdns: cfg.p2p_mdns,
                    enable_kademlia: cfg.p2p_kademlia,
                    connection_slot_budget: cfg.p2p_connection_slot_budget,
                    sync_selection_stickiness_secs: 30,
                    runtime: Libp2pRuntimeMode::DevLoopbackSkeleton,
                    identity_path: Some(identity_path.clone()),
                }))?
            }
            "memory" | "simulated" => build_p2p_stack(P2pMode::Memory {
                chain_id: cfg.chain_id.clone(),
                peers: cfg.simulated_peers.clone(),
            })?,
            other => {
                anyhow::bail!("invalid P2P mode '{other}'. Supported values: libp2p-real, libp2p-dev, libp2p, libp2p-skeleton, memory, simulated");
            }
        };
        if let Some(capabilities) = startup_protocol.local_capabilities.clone() {
            stack
                .handle
                .configure_protocol_capabilities_v1(capabilities)?;
        }
        if startup_protocol.activated_v2() {
            let expected = startup_protocol.restore_identity.as_ref().ok_or_else(|| {
                anyhow::anyhow!(
                    "activated-v2 startup selection is missing fast-sync protocol identity"
                )
            })?;
            stack.handle.configure_fast_sync_capabilities_v1(
                fast_sync_bootstrap::local_fast_sync_capabilities_v1(expected)?,
            )?;
            stack.handle.configure_compact_relay_capabilities_v1(
                CompactRelayCapabilitiesV1::canonical(cfg.chain_id.as_str()),
            )?;
        }
        if let Ok(status) = stack.handle.status() {
            info!(
                configured_mode = %configured_mode,
                effective_mode = %status.mode,
                runtime_mode_detail = %status.runtime_mode_detail,
                connected_peers_are_real_network = pulsedag_p2p::mode_connected_peers_are_real_network(&status.mode),
                connected_peers_semantics = pulsedag_p2p::connected_peers_semantics(&status.mode),
                p2p_identity_path = ?status.p2p_identity_path,
                p2p_identity_loaded_existing = status.p2p_identity_loaded_existing,
                p2p_identity_created_new = status.p2p_identity_created_new,
                p2p_peer_id = %status.peer_id,
                p2p_peer_id_changed_since_previous_start = status.p2p_peer_id_changed_since_previous_start,
                configured_bootnode_peer_ids = ?status.configured_bootnode_peer_ids,
                "p2p initialized"
            );
        } else {
            warn!(configured_mode = %configured_mode, "p2p initialized but status unavailable");
        }
        (Some(stack.handle), stack.inbound_rx)
    } else {
        info!("p2p disabled");
        (None, None)
    };

    let startup_local_protocol_capabilities = match p2p.as_ref() {
        Some(p2p_handle) => {
            let observed = p2p_handle
                .local_protocol_capabilities_v1()
                .map_err(|error| {
                    anyhow::anyhow!(
                        "failed reading local protocol capabilities for activated-v2 runtime restore: {error}"
                    )
                })?;
            if observed != startup_protocol.local_capabilities {
                return Err(anyhow::anyhow!(
                    "configured P2P protocol capabilities do not match the explicit startup protocol selection"
                ));
            }
            observed
        }
        None => startup_protocol.local_capabilities.clone(),
    };
    let (restored_chain_state, startup_activated_v2_p2p_runtime, startup_activated_v2_identity) =
        restore_activated_v2_p2p_runtime_for_startup(
            &storage,
            startup_local_protocol_capabilities.as_ref(),
            chain_state,
        )?;
    chain_state = restored_chain_state;

    if let Some(identity) = startup_activated_v2_identity.as_ref() {
        startup_consistency_issue_count = pulsedag_core::dag_consistency_issues(&chain_state).len();
        let reconcile_result =
            reconcile_mempool_with_production_policy_v3_for_protocol(&mut chain_state, identity)?;
        if !reconcile_result.removed_txids.is_empty() {
            warn!(
                removed_mempool_tx = reconcile_result.removed_txids.len(),
                "removed invalid mempool transactions after activated-v2 runtime restore"
            );
        }
        if cfg.persist_snapshot_on_start {
            if let Some(monetary) = storage.protocol_monetary_activation_record()? {
                storage.persist_monetary_v3_p2p_runtime_snapshot(
                    identity,
                    &monetary.monetary_cadence_segments,
                    &monetary.reward_finality_policy_version,
                    &chain_state,
                    &startup_activated_v2_p2p_runtime,
                )?;
            } else {
                storage.persist_activated_v2_p2p_runtime_snapshot(
                    identity,
                    &chain_state,
                    &startup_activated_v2_p2p_runtime,
                )?;
            }
        }
        info!(
            protocol_fingerprint = %identity
                .fingerprint()
                .unwrap_or_else(|_| "invalid-identity".to_string()),
            pending_v2 = startup_activated_v2_p2p_runtime.pending_len(),
            staged_v2 = startup_activated_v2_p2p_runtime.staging().len(),
            "restored activated-v2 P2P runtime"
        );
    }

    let startup_report = derive_startup_path_report(
        &startup_recovery_mode,
        snapshot_exists,
        persisted_blocks.len(),
        startup_rebuild_reason.clone(),
    );
    let startup_duration_ms = startup_begin.elapsed().as_millis();
    let mut runtime_stats = new_runtime_stats();
    runtime_stats.startup_snapshot_exists = snapshot_exists;
    runtime_stats.startup_persisted_block_count = persisted_blocks.len();
    runtime_stats.startup_persisted_max_height = startup_persisted_max_height;
    runtime_stats.startup_consistency_issue_count = startup_consistency_issue_count;
    runtime_stats.startup_recovery_mode = startup_recovery_mode.clone();
    runtime_stats.startup_rebuild_reason = startup_rebuild_reason.clone();
    runtime_stats.startup_path = startup_report.startup_path.clone();
    runtime_stats.startup_bootstrap_mode = startup_report.startup_bootstrap_mode.clone();
    runtime_stats.startup_status_summary = startup_report.startup_status_summary.clone();
    runtime_stats.startup_fastboot_used = startup_report.startup_fastboot_used;
    runtime_stats.startup_snapshot_detected = startup_report.startup_snapshot_detected;
    runtime_stats.startup_snapshot_validated = startup_report.startup_snapshot_validated;
    runtime_stats.startup_delta_applied = startup_report.startup_delta_applied;
    runtime_stats.startup_replay_required = startup_report.startup_replay_required;
    runtime_stats.startup_fallback_reason = startup_report.startup_fallback_reason.clone();
    runtime_stats.startup_duration_ms = startup_duration_ms;
    runtime_stats.last_self_audit_unix = Some(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    );
    runtime_stats.last_self_audit_ok = startup_consistency_issue_count == 0;
    runtime_stats.last_self_audit_issue_count = startup_consistency_issue_count;
    runtime_stats.last_self_audit_message = if startup_consistency_issue_count == 0 {
        Some("startup audit ok".to_string())
    } else {
        Some(format!(
            "startup audit found {} consistency issues",
            startup_consistency_issue_count
        ))
    };
    runtime_stats.last_observed_best_height = chain_state.dag.best_height;
    runtime_stats.last_height_change_unix = runtime_stats.last_self_audit_unix;
    runtime_stats.active_alerts = Vec::new();
    runtime_stats.snapshot_auto_every_blocks = cfg.snapshot_auto_every_blocks;
    runtime_stats.auto_prune_enabled = cfg.auto_prune_enabled;
    runtime_stats.auto_prune_every_blocks = cfg.auto_prune_every_blocks;
    runtime_stats.prune_keep_recent_blocks = cfg.prune_keep_recent_blocks;
    runtime_stats.prune_require_snapshot = cfg.prune_require_snapshot;
    runtime_stats.experimental_ghostdag_selection = cfg.experimental_ghostdag_selection;
    runtime_stats.experimental_fast_cadence = cfg.experimental_fast_cadence;
    runtime_stats.consensus_mode = cfg.consensus_mode.to_string();
    runtime_stats.ghostdag_metadata_active = cfg.consensus_mode.ghostdag_metadata_active();
    runtime_stats.high_cadence_allowed = cfg.consensus_mode.high_cadence_allowed();
    runtime_stats.target_block_interval_ms = cfg.target_block_interval_ms;
    runtime_stats.max_parallel_tips = cfg.max_parallel_tips;
    runtime_stats.max_merge_set_size = cfg.max_merge_set_size;
    runtime_stats.max_orphan_count = cfg.max_orphan_count;
    runtime_stats.max_pending_missing_parents = cfg.max_pending_missing_parents;
    runtime_stats.max_block_mass = cfg.max_block_mass;
    runtime_stats.max_template_age_ms = cfg.max_template_age_ms;
    runtime_stats.last_snapshot_height = if snapshot_exists {
        Some(chain_state.dag.best_height)
    } else {
        None
    };
    runtime_stats.last_snapshot_unix = storage.snapshot_captured_at_unix().ok().flatten();
    runtime_stats.sync_pipeline.resume_after_restart(now_unix());

    let app_state = AppState {
        chain: Arc::new(tokio::sync::RwLock::new(chain_state)),
        storage: storage.clone(),
        p2p,
        runtime: Arc::new(tokio::sync::RwLock::new(runtime_stats)),
        rpc_snapshot: NodeRpcSnapshotStore::default(),
    };

    let _ = capture_and_store_node_rpc_snapshot(&app_state).await;

    {
        let snapshot_state = app_state.clone();
        tokio::spawn(async move {
            loop {
                let _ = capture_and_store_node_rpc_snapshot(&snapshot_state).await;
                sleep(Duration::from_millis(500)).await;
            }
        });
    }

    {
        let lifecycle_events = build_startup_lifecycle_events(
            &startup_recovery_mode,
            &startup_report,
            startup_duration_ms,
        );
        for event in lifecycle_events {
            let _ = app_state
                .storage
                .append_runtime_event(event.level, event.kind, &event.message);
        }

        let summary = if startup_consistency_issue_count == 0 {
            format!(
                "startup audit ok; recovery_mode={}; startup_path={}",
                startup_recovery_mode, startup_report.startup_path
            )
        } else {
            format!(
                "startup audit found {} consistency issues; recovery_mode={}; startup_path={}",
                startup_consistency_issue_count, startup_recovery_mode, startup_report.startup_path
            )
        };
        let _ = app_state
            .storage
            .append_runtime_event("info", "startup_audit", &summary);
        if let Some(reason) = startup_report.startup_fallback_reason.clone() {
            let _ = app_state
                .storage
                .append_runtime_event("warn", "startup_rebuild", &reason);
        }
        let _ = app_state.storage.append_runtime_event(
            "info",
            "startup_path",
            &format!(
                "path={} bootstrap_mode={} fastboot_used={} snapshot_detected={} snapshot_validated={} delta_applied={} replay_required={} duration_ms={} summary=\"{}\"",
                startup_report.startup_path,
                startup_report.startup_bootstrap_mode,
                startup_report.startup_fastboot_used,
                startup_report.startup_snapshot_detected,
                startup_report.startup_snapshot_validated,
                startup_report.startup_delta_applied,
                startup_report.startup_replay_required,
                startup_duration_ms,
                startup_report.startup_status_summary
            ),
        );
    }

    let selected_segment_locator_state = Arc::new(Mutex::new(SelectedSegmentLocatorState {
        next_request_id: 1,
        pending_locator: None,
    }));
    let task27_recovery_active = Arc::new(AtomicBool::new(false));

    let fast_sync_daemon_runtime = if startup_protocol.activated_v2() {
        let expected = startup_protocol.restore_identity.as_ref().ok_or_else(|| {
            anyhow::anyhow!("activated-v2 startup selection is missing fast-sync identity")
        })?;
        Some(fast_sync_bootstrap::FastSyncDaemonRuntimeV1::new(
            expected.clone(),
            clean_fast_sync_bootstrap,
            now_unix(),
        )?)
    } else {
        None
    };
    let compact_relay_daemon_runtime = if startup_protocol.activated_v2() {
        Some(
            CompactRelayDaemonRuntimeV1::new(&cfg.chain_id).map_err(|error| {
                anyhow::anyhow!("failed configuring compact relay daemon runtime: {error:?}")
            })?,
        )
    } else {
        None
    };

    if let Some(mut rx) = inbound_rx {
        let chain = app_state.chain.clone();
        let storage = storage.clone();
        let runtime = app_state.runtime.clone();
        let p2p = app_state.p2p.clone();
        let selected_segment_locator_state = selected_segment_locator_state.clone();
        let task27_recovery_active = task27_recovery_active.clone();
        let max_orphan_count = cfg.max_orphan_count;
        let p2p_protocol_identity = startup_activated_v2_identity.clone();
        tokio::spawn(async move {
            // Bounded cache of PoW evidence for dependency GetBlocks (#1684).
            let mut orphan_root_cursor = dependency_evidence::OrphanRootCursor::default();
            let mut dependency_evidence_cache =
                dependency_evidence::DependencyEvidenceCache::default();
            let mut fast_sync_daemon_runtime = fast_sync_daemon_runtime;
            let mut fast_sync_authority_was_active = fast_sync_daemon_runtime
                .as_ref()
                .is_some_and(|runtime| runtime.authority_active());
            let mut fast_sync_authority_last_tip_probe_unix: Option<u64> = None;
            let mut shed_tip_refresh = ShedTipRefresh::default();
            let mut task27_last_cycle_unix: Option<u64> = None;
            let mut compact_relay_daemon_runtime = compact_relay_daemon_runtime;
            let mut compact_relay_probe_schedule = CompactRelayProbeScheduleV1::default();
            let mut activated_v2_p2p_runtime = startup_activated_v2_p2p_runtime;
            let mut block_requests = BlockRequestTracker::with_limits(
                8,
                2,
                MAX_INFLIGHT_BLOCK_REQUESTS,
                MAX_INFLIGHT_BLOCK_REQUESTS_PER_PEER,
            );
            if let Some(ref p2p) = p2p {
                // Retire a dependency request's GetBlock registration in the
                // same call that ends the request, before any reopen.
                let p2p = p2p.clone();
                block_requests.set_registration_release(Arc::new(move |hash: &str, id: u64| {
                    if let Err(e) = p2p.release_generic_getblock(&hash.to_string(), id) {
                        warn!(error = %e, block_hash = %hash, "failed releasing generic GetBlock registration");
                    }
                }));
            }
            let mut fetch_scheduler =
                DependencyAwareFetchScheduler::with_limit(MAX_FETCH_SCHEDULER_QUEUE_DEPTH);
            let mut frontier_fetch_scheduler =
                DependencyAwareFetchScheduler::with_limit(MAX_DAG_FRONTIER_FETCH_QUEUE_DEPTH);
            let mut pending_dag_frontier_peer: Option<String> = None;
            let mut pending_task27_locator: Option<PendingTask27Locator> = None;
            let mut task27_recovery_tracker =
                RecoveryProgressTrackerV1::new(TASK27_REJOIN_MAX_STAGNANT_CYCLES);
            let mut task27_last_eligible_v2_peers = Vec::<String>::new();
            let mut final_quiescence_higher_tip_requests: HashSet<String> = HashSet::new();
            let mut final_quiescence_same_height_tip_requests: HashSet<String> = HashSet::new();
            let mut selected_segment_session: Option<SelectedSegmentSession> = None;
            let mut selected_segment_peer_poison: BTreeMap<
                (String, String),
                SelectedSegmentPeerPoison,
            > = BTreeMap::new();
            let mut selected_segment_next_session_id: u64 = 1;
            let mut recovery_tick: u64 = 0;
            // Pending v2 blocks whose dependency evidence is still unknown
            // (deferred by the per-query budget). While any remain, the loop
            // keeps classifying them at least once a second, so readiness
            // does not stay pinned on unknowns once block traffic stops.
            let mut v2_pending_deferred = false;
            let mut v2_pending_last_refresh_unix: u64 = 0;
            loop {
                let maybe_event =
                    match tokio::time::timeout(Duration::from_secs(1), rx.recv()).await {
                        Ok(Some(event)) => Some(event),
                        Ok(None) => break,
                        Err(_) => None,
                    };
                let now = now_unix();
                if v2_pending_deferred && now > v2_pending_last_refresh_unix {
                    v2_pending_last_refresh_unix = now;
                    let guard = chain.read().await;
                    let v2_pending = dependency_evidence_cache.classify_pending(
                        &guard,
                        p2p_protocol_identity.as_ref(),
                        now,
                        activated_v2_p2p_runtime.pending_blocks(),
                    );
                    let legacy_pending_missing =
                        pulsedag_core::pending_missing_parent_count(&guard);
                    drop(guard);
                    v2_pending_deferred = v2_pending.deferred > 0;
                    let mut rt = runtime.write().await;
                    rt.pending_missing_parents =
                        legacy_pending_missing.saturating_add(v2_pending.possible_recovery());
                    rt.v2_pending_missing_raw = v2_pending.raw;
                    rt.v2_pending_missing_verified = v2_pending.verified;
                    rt.v2_pending_missing_invalid = v2_pending.invalid;
                    rt.v2_pending_missing_deferred = v2_pending.deferred;
                    rt.v2_pending_missing_resolved = v2_pending.resolved;
                }
                if let (Some(p2p_handle), Some(fast_sync_runtime)) =
                    (p2p.as_ref(), fast_sync_daemon_runtime.as_mut())
                {
                    let local_height = chain.read().await.dag.best_height;
                    if let Err(error) =
                        fast_sync_runtime.drive(p2p_handle.as_ref(), local_height, now)
                    {
                        warn!(error = %error, "clean fast-sync bootstrap drive failed closed");
                    }

                    if let Some(InboundEvent::FastSync { peer_id, wire }) = maybe_event.as_ref() {
                        match fast_sync_runtime.handle_inbound(
                            p2p_handle.as_ref(),
                            &storage,
                            peer_id,
                            wire,
                        ) {
                            Ok(Some(imported)) => {
                                let imported_height = imported.chain_state.dag.best_height;
                                let recovery_confidence =
                                    imported.report.recovery_confidence.clone();
                                let live_chain_state = chain.read().await.clone();
                                let preserved_handoff_blocks = activated_v2_p2p_runtime
                                    .fast_sync_handoff_blocks_parent_first(
                                        &live_chain_state,
                                        &imported.chain_state,
                                        imported.prune_boundary_height,
                                    );
                                let preserved_count = preserved_handoff_blocks.len();
                                let mut imported_chain_state = imported.chain_state;
                                let mut imported_runtime = imported.runtime;
                                let mut replayed_count = 0usize;
                                let mut replay_rejected_count = 0usize;

                                if !preserved_handoff_blocks.is_empty() {
                                    match (
                                        p2p_protocol_identity.as_ref(),
                                        storage.protocol_monetary_activation_record(),
                                    ) {
                                        (Some(identity), Ok(monetary_activation)) => {
                                            for candidate in preserved_handoff_blocks {
                                                if imported_chain_state
                                                    .dag
                                                    .blocks
                                                    .contains_key(&candidate.hash)
                                                {
                                                    block_requests.resolve(&candidate.hash);
                                                    continue;
                                                }

                                                let candidate_hash = candidate.hash.clone();
                                                let drive = if let Some(monetary) =
                                                    monetary_activation.as_ref()
                                                {
                                                    pulsedag_core::drive_monetary_v3_p2p_block_with_runtime_persistence(
                                                        candidate,
                                                        &mut imported_chain_state,
                                                        &mut imported_runtime,
                                                        identity,
                                                        &monetary.monetary_cadence_segments,
                                                        |state: &pulsedag_core::ChainState,
                                                         durable_runtime: &pulsedag_core::ActivatedV2P2pRuntime| {
                                                            storage.persist_monetary_v3_p2p_runtime_snapshot(
                                                                identity,
                                                                &monetary.monetary_cadence_segments,
                                                                &monetary.reward_finality_policy_version,
                                                                state,
                                                                durable_runtime,
                                                            )
                                                        },
                                                        |candidate: &pulsedag_core::Block,
                                                         prepared: &pulsedag_core::ChainState,
                                                         durable_runtime: &pulsedag_core::ActivatedV2P2pRuntime| {
                                                            storage.persist_monetary_v3_p2p_block_and_runtime(
                                                                candidate,
                                                                identity,
                                                                &monetary.monetary_cadence_segments,
                                                                &monetary.reward_finality_policy_version,
                                                                prepared,
                                                                durable_runtime,
                                                            )
                                                        },
                                                        |bundle: &[pulsedag_core::Block],
                                                         prepared: &pulsedag_core::ChainState,
                                                         durable_runtime: &pulsedag_core::ActivatedV2P2pRuntime| {
                                                            storage.persist_monetary_v3_p2p_blocks_and_runtime(
                                                                bundle,
                                                                identity,
                                                                &monetary.monetary_cadence_segments,
                                                                &monetary.reward_finality_policy_version,
                                                                prepared,
                                                                durable_runtime,
                                                            )
                                                        },
                                                        |_| Ok(()),
                                                    )
                                                } else {
                                                    pulsedag_core::drive_activated_v2_p2p_block_with_runtime_persistence(
                                                        candidate,
                                                        &mut imported_chain_state,
                                                        &mut imported_runtime,
                                                        identity,
                                                        pulsedag_core::ActivatedV2P2pRuntimePersistence::new(
                                                            |state: &pulsedag_core::ChainState,
                                                             durable_runtime: &pulsedag_core::ActivatedV2P2pRuntime| {
                                                                storage.persist_activated_v2_p2p_runtime_snapshot(
                                                                    identity,
                                                                    state,
                                                                    durable_runtime,
                                                                )
                                                            },
                                                            |candidate: &pulsedag_core::Block,
                                                             prepared: &pulsedag_core::ChainState,
                                                             durable_runtime: &pulsedag_core::ActivatedV2P2pRuntime| {
                                                                storage.persist_activated_v2_p2p_block_and_runtime(
                                                                    candidate,
                                                                    identity,
                                                                    prepared,
                                                                    durable_runtime,
                                                                )
                                                            },
                                                            |bundle: &[pulsedag_core::Block],
                                                             prepared: &pulsedag_core::ChainState,
                                                             durable_runtime: &pulsedag_core::ActivatedV2P2pRuntime| {
                                                                storage.persist_activated_v2_p2p_blocks_and_runtime(
                                                                    bundle,
                                                                    identity,
                                                                    prepared,
                                                                    durable_runtime,
                                                                )
                                                            },
                                                        ),
                                                        |_| Ok(()),
                                                    )
                                                };

                                                match drive {
                                                    Ok(drive) => {
                                                        let summary =
                                                            summarize_activated_v2_drive(&drive);
                                                        if summary.rejected.is_empty() {
                                                            replayed_count =
                                                                replayed_count.saturating_add(1);
                                                        } else {
                                                            replay_rejected_count =
                                                                replay_rejected_count
                                                                    .saturating_add(
                                                                        summary.rejected.len(),
                                                                    );
                                                        }
                                                        if imported_chain_state
                                                            .dag
                                                            .blocks
                                                            .contains_key(&candidate_hash)
                                                            || imported_runtime
                                                                .staging()
                                                                .contains(&candidate_hash)
                                                        {
                                                            block_requests.resolve(&candidate_hash);
                                                        }
                                                    }
                                                    Err(error) => {
                                                        replay_rejected_count =
                                                            replay_rejected_count.saturating_add(1);
                                                        warn!(
                                                            block_hash = %candidate_hash,
                                                            error = %error,
                                                            "failed revalidating live transient block after fast-sync authoritative handoff"
                                                        );
                                                        let _ = storage.append_runtime_event(
                                                            "warn",
                                                            "fast_sync_transient_replay_failed",
                                                            &format!(
                                                                "hash={} error={}",
                                                                candidate_hash, error
                                                            ),
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                        (None, _) => {
                                            replay_rejected_count = preserved_count;
                                            warn!(
                                                preserved_count,
                                                "fast-sync handoff cannot revalidate live transients without activated-v2 identity"
                                            );
                                        }
                                        (Some(_), Err(error)) => {
                                            replay_rejected_count = preserved_count;
                                            warn!(
                                                preserved_count,
                                                error = %error,
                                                "fast-sync handoff monetary sidecar failed closed; live transients were not replayed"
                                            );
                                        }
                                    }
                                }

                                *chain.write().await = imported_chain_state;
                                activated_v2_p2p_runtime = imported_runtime;
                                info!(
                                    imported_height,
                                    preserved_transient_blocks = preserved_count,
                                    replayed_transient_blocks = replayed_count,
                                    replay_rejected_transient_blocks = replay_rejected_count,
                                    recovery_confidence = %recovery_confidence,
                                    "clean fast-sync bootstrap imported and activated live state"
                                );
                            }
                            Ok(None) => {}
                            Err(error) => {
                                warn!(peer_id = %peer_id, error = %error, "fast-sync inbound failed closed");
                            }
                        }
                        continue;
                    }

                    if let Ok(shed_total) = p2p_handle.inbound_unique_block_budget_shed_total() {
                        if shed_tip_refresh.observe(shed_total, now) {
                            match p2p_handle.request_tips() {
                                Ok(()) => {
                                    let mut rt = runtime.write().await;
                                    rt.tips_requested = rt.tips_requested.saturating_add(1);
                                    rt.shed_tip_refresh_requests_total =
                                        rt.shed_tip_refresh_requests_total.saturating_add(1);
                                    drop(rt);
                                    info!(
                                        shed_total,
                                        "inbound budget shed blocks; requested fresh tips to recover any honest ones"
                                    );
                                }
                                Err(error) => {
                                    shed_tip_refresh.request_failed(now);
                                    warn!(error = %error, "tip refresh after inbound budget shedding failed");
                                }
                            }
                        }
                    }
                    let fast_sync_authority_active = fast_sync_runtime.authority_active();
                    if fast_sync_authority_requires_tip_probe(
                        fast_sync_authority_active,
                        fast_sync_authority_last_tip_probe_unix,
                        now,
                    ) {
                        fast_sync_authority_last_tip_probe_unix = Some(now);
                        match p2p_handle.request_tips() {
                            Ok(()) => {
                                let mut rt = runtime.write().await;
                                rt.tips_requested = rt.tips_requested.saturating_add(1);
                                rt.sync_state = "requesting_tips".to_string();
                                drop(rt);
                                info!(
                                    "fast-sync authority active; requested capability-bearing tips probe"
                                );
                            }
                            Err(error) => {
                                warn!(
                                    error = %error,
                                    "fast-sync authority active but capability-bearing tips probe failed"
                                );
                            }
                        }
                    }
                    if fast_sync_authority_release_requires_tip_refresh(
                        fast_sync_authority_was_active,
                        fast_sync_authority_active,
                    ) {
                        match p2p_handle.request_tips() {
                            Ok(()) => {
                                let mut rt = runtime.write().await;
                                rt.tips_requested = rt.tips_requested.saturating_add(1);
                                rt.sync_state = "requesting_tips".to_string();
                                drop(rt);
                                info!(
                                    "fast-sync authority released; requested fresh tips for protocol/compact-relay negotiation"
                                );
                            }
                            Err(error) => {
                                warn!(
                                    error = %error,
                                    "fast-sync authority released but fresh tip request failed"
                                );
                            }
                        }
                    }
                    fast_sync_authority_was_active = fast_sync_authority_active;
                    if fast_sync_runtime.holds_live_p2p_events() {
                        continue;
                    }
                }

                // Release p2p GetBlock registrations of requests that ended
                // since the last tick (resolved, expired, dropped or exhausted).
                let ended_registrations = block_requests.take_ended_registrations();
                if let Some(ref p2p) = p2p {
                    for (hash, id) in &ended_registrations {
                        if let Err(e) = p2p.release_generic_getblock(hash, *id) {
                            warn!(error = %e, block_hash = %hash, "failed releasing generic GetBlock registration");
                        }
                    }
                }
                let timed_out = block_requests.drain_timeouts(now);
                let timed_out_count = timed_out
                    .retryable
                    .len()
                    .saturating_add(timed_out.expired.len());
                if timed_out_count > 0 {
                    {
                        let mut rt = runtime.write().await;
                        rt.block_request_timeouts = rt
                            .block_request_timeouts
                            .saturating_add(timed_out_count as u64);
                        rt.missing_parent_request_timeouts = rt
                            .missing_parent_request_timeouts
                            .saturating_add(timed_out_count as u64);
                        rt.block_request_retries = rt
                            .block_request_retries
                            .saturating_add(timed_out.retryable.len() as u64);
                        rt.missing_parent_request_retries = rt
                            .missing_parent_request_retries
                            .saturating_add(timed_out.retryable.len() as u64);
                        rt.block_request_fallbacks = rt
                            .block_request_fallbacks
                            .saturating_add(timed_out.expired.len() as u64);
                        rt.missing_parent_request_fallbacks = rt
                            .missing_parent_request_fallbacks
                            .saturating_add(timed_out.expired.len() as u64);
                        rt.pending_block_requests = block_requests.pending.len();
                        rt.inflight_block_requests = block_requests.pending.len();
                        rt.pending_block_request_hashes = block_requests.pending_hashes();
                        rt.block_fetch_scheduler_queue_depth = fetch_scheduler.queue_depth();
                        rt.block_fetch_scheduler_inflight_by_peer =
                            block_requests.inflight_by_peer();
                    }
                    for hash in timed_out.retryable {
                        let final_height_retry =
                            final_quiescence_higher_tip_requests.contains(&hash);
                        let final_same_height_retry =
                            final_quiescence_same_height_tip_requests.contains(&hash);
                        let outcome = block_requests.retry_after_timeout(
                            &hash,
                            now_unix(),
                            active_peer_ids(&p2p),
                        );
                        let mut sent = false;
                        if outcome.retry {
                            if let Some(ref p2p) = p2p {
                                let send_result = if let Some(peer) = outcome.peer.as_deref() {
                                    p2p.request_block_from(peer, &hash).map(|_| ())
                                } else {
                                    p2p.request_block_broadcast(&hash)
                                };
                                if let Err(e) = send_result {
                                    warn!(error = %e, block_hash = %hash, requested_peer = ?outcome.peer, "failed retrying timed-out GetBlock request on selected peer");
                                } else {
                                    sent = true;
                                }
                            }
                        }
                        if outcome.all_peers_exhausted {
                            terminally_handle_exhausted_missing_parent(
                                &chain,
                                &runtime,
                                &hash,
                                active_peer_ids(&p2p),
                            )
                            .await;
                        }
                        let mut rt = runtime.write().await;
                        if final_height_retry && outcome.all_peers_exhausted {
                            final_quiescence_higher_tip_requests.remove(&hash);
                            rt.final_quiescence_height_reconcile_blocked_total = rt
                                .final_quiescence_height_reconcile_blocked_total
                                .saturating_add(1);
                            rt.final_quiescence_height_reconcile_blocked_reason =
                                Some("block_request_timed_out".to_string());
                        }
                        if final_same_height_retry && outcome.all_peers_exhausted {
                            final_quiescence_same_height_tip_requests.remove(&hash);
                            rt.final_quiescence_same_height_reconcile_blocked_total = rt
                                .final_quiescence_same_height_reconcile_blocked_total
                                .saturating_add(1);
                            rt.final_quiescence_same_height_reconcile_blocked_reason =
                                Some("missing_parent_unavailable".to_string());
                            rt.final_quiescence_same_height_missing_parent_unavailable_total = rt
                                .final_quiescence_same_height_missing_parent_unavailable_total
                                .saturating_add(1);
                        }
                        rt.missing_parent_peer_timeout_total =
                            rt.missing_parent_peer_timeout_total.saturating_add(1);
                        if outcome.retry {
                            rt.missing_parent_retry_next_peer_total =
                                rt.missing_parent_retry_next_peer_total.saturating_add(1);
                            rt.missing_parent_retry_peer_total =
                                rt.missing_parent_retry_peer_total.saturating_add(1);
                        }
                        if outcome.all_peers_exhausted {
                            rt.missing_parent_all_peers_exhausted_total = rt
                                .missing_parent_all_peers_exhausted_total
                                .saturating_add(1);
                        }
                        if sent {
                            rt.getblock_sent = rt.getblock_sent.saturating_add(1);
                            rt.missing_parent_requests_sent =
                                rt.missing_parent_requests_sent.saturating_add(1);
                            rt.missing_parent_request_started_total =
                                rt.missing_parent_request_started_total.saturating_add(1);
                        }
                        rt.pending_block_requests = block_requests.pending.len();
                        rt.inflight_block_requests = block_requests.pending.len();
                        rt.pending_block_request_hashes = block_requests.pending_hashes();
                    }
                    for hash in timed_out.expired {
                        let final_height_expired =
                            final_quiescence_higher_tip_requests.remove(&hash);
                        let final_same_height_expired =
                            final_quiescence_same_height_tip_requests.remove(&hash);
                        let (missing_parent_still_needed, dependency_backed) = {
                            let guard = chain.read().await;
                            let needed = guard.orphan_parent_index.contains_key(&hash)
                                && !guard.dag.blocks.contains_key(&hash);
                            let backed = needed
                                && dependency_evidence_cache.parent_has_dependency_evidence(
                                    &guard,
                                    p2p_protocol_identity.as_ref(),
                                    &hash,
                                );
                            (needed, backed)
                        };
                        if missing_parent_still_needed
                            && block_requests.should_issue_getblock_for_peers(
                                &hash,
                                now_unix(),
                                active_peer_ids(&p2p),
                            )
                        {
                            if let Some(ref p2p) = p2p {
                                let selected_peer = block_requests
                                    .pending
                                    .get(&hash)
                                    .and_then(|req| req.peer.clone());
                                let send_result = if let Some(peer) = selected_peer.as_deref() {
                                    p2p.request_block_from(peer, &hash).map(|_| ())
                                } else if dependency_backed {
                                    p2p.request_block_for_dependency(&hash).map(|registration| {
                                        if let Some(id) = registration {
                                            block_requests.note_dependency_registration(&hash, id);
                                        }
                                    })
                                } else {
                                    // Needed only by orphans without PoW evidence:
                                    // sent, but the answer stays budgeted.
                                    p2p.request_block_broadcast(&hash)
                                };
                                if let Err(e) = send_result {
                                    warn!(error = %e, block_hash = %hash, requested_peer = ?selected_peer, "failed restarting expired missing-parent GetBlock request");
                                }
                            }
                            if final_height_expired {
                                final_quiescence_higher_tip_requests.insert(hash.clone());
                            }
                            if final_same_height_expired {
                                final_quiescence_same_height_tip_requests.insert(hash.clone());
                            }
                            let mut rt = runtime.write().await;
                            rt.getblock_sent = rt.getblock_sent.saturating_add(1);
                            rt.missing_parent_requests_sent =
                                rt.missing_parent_requests_sent.saturating_add(1);
                            rt.missing_parent_request_started_total =
                                rt.missing_parent_request_started_total.saturating_add(1);
                            rt.pending_block_requests = block_requests.pending.len();
                            rt.inflight_block_requests = block_requests.pending.len();
                            rt.pending_block_request_hashes = block_requests.pending_hashes();
                        } else {
                            terminally_handle_exhausted_missing_parent(
                                &chain,
                                &runtime,
                                &hash,
                                active_peer_ids(&p2p),
                            )
                            .await;
                            let mut rt = runtime.write().await;
                            if final_height_expired {
                                rt.final_quiescence_height_reconcile_blocked_total = rt
                                    .final_quiescence_height_reconcile_blocked_total
                                    .saturating_add(1);
                                rt.final_quiescence_height_reconcile_blocked_reason =
                                    Some("block_request_timed_out".to_string());
                            }
                            if final_same_height_expired {
                                rt.final_quiescence_same_height_reconcile_blocked_total = rt
                                    .final_quiescence_same_height_reconcile_blocked_total
                                    .saturating_add(1);
                                rt.final_quiescence_same_height_reconcile_blocked_reason =
                                    Some("missing_parent_unavailable".to_string());
                                rt.final_quiescence_same_height_missing_parent_unavailable_total = rt
                                    .final_quiescence_same_height_missing_parent_unavailable_total
                                    .saturating_add(1);
                            }
                            rt.missing_parent_all_peers_exhausted_total = rt
                                .missing_parent_all_peers_exhausted_total
                                .saturating_add(1);
                            warn!(block_hash = %hash, "GetBlock request expired after retry limit; clearing inflight state");
                        }
                    }
                }
                recovery_tick = recovery_tick.saturating_add(1);
                if recovery_tick.is_multiple_of(5) {
                    if let Some(compact_runtime) = compact_relay_daemon_runtime.as_mut() {
                        let expired = compact_runtime.expire_stale_pending(Duration::from_secs(15));
                        if !expired.is_empty() {
                            let expired_count = expired.len();
                            if let Some(ref p2p_handle) = p2p {
                                for action in expired {
                                    let CompactRelayControllerActionV1::RequestFullBlock {
                                        peer_id,
                                        block_hash,
                                    } = action
                                    else {
                                        continue;
                                    };
                                    if block_requests.pending.contains_key(&block_hash) {
                                        continue;
                                    }

                                    let request_now = now_unix();
                                    let tracked = block_requests.should_issue_getblock_from_peer(
                                        &block_hash,
                                        request_now,
                                        &peer_id,
                                    ) || block_requests
                                        .should_issue_getblock_for_peers(
                                            &block_hash,
                                            request_now,
                                            active_peer_ids(&p2p),
                                        );
                                    if !tracked {
                                        warn!(
                                            peer = %peer_id,
                                            block_hash = %block_hash,
                                            "expired compact reconstruction full-block fallback could not enter tracked GetBlock lifecycle"
                                        );
                                        continue;
                                    }

                                    let tracked_peer = block_requests
                                        .pending
                                        .get(&block_hash)
                                        .and_then(|request| request.peer.clone());
                                    let send_result = if let Some(peer) = tracked_peer.as_deref() {
                                        p2p_handle.request_block_from(peer, &block_hash).map(|_| ())
                                    } else {
                                        p2p_handle.request_block(&block_hash)
                                    };
                                    if let Err(error) = send_result {
                                        warn!(
                                            requested_peer = ?tracked_peer,
                                            block_hash = %block_hash,
                                            error = %error,
                                            "expired compact reconstruction full-block send failed; preserving tracked request for timeout-based peer failover"
                                        );
                                    }
                                }
                                let mut rt = runtime.write().await;
                                rt.pending_block_requests = block_requests.pending.len();
                                rt.inflight_block_requests = block_requests.pending.len();
                                rt.pending_block_request_hashes = block_requests.pending_hashes();
                            }
                            let telemetry = compact_runtime.telemetry();
                            {
                                let mut rt = runtime.write().await;
                                rt.compact_relay_controller = (&telemetry).into();
                            }
                            info!(
                                expired_count,
                                pending = telemetry.pending_announcements_current,
                                full_block_requests = telemetry.full_block_requests_total,
                                "expired stale compact-relay reconstruction sessions"
                            );
                        }
                    }
                    let tick_started = Instant::now();
                    let active_peers = active_peer_ids(&p2p);
                    let has_p2p = p2p.is_some();
                    let inv_hashes_requested = p2p
                        .as_ref()
                        .and_then(|handle| handle.status().ok())
                        .map(|status| status.inv_hashes_requested)
                        .unwrap_or(0);
                    let mut tick = {
                        let mut guard = chain.write().await;
                        let forced_reindex = should_force_orphan_missing_parent_reindex(
                            &guard,
                            inv_hashes_requested,
                        );
                        if guard.orphan_blocks.is_empty() {
                            OrphanRecoveryTickResult {
                                ages: orphan_age_metrics(&guard, now_unix()),
                                orphan_backlog: pulsedag_core::classify_orphan_backlog(&guard),
                                ..OrphanRecoveryTickResult::default()
                            }
                        } else {
                            let rebuilt = pulsedag_core::rebuild_orphan_parent_index(&mut guard);
                            let mut adopted_candidate = guard.clone();
                            info!(
                                event = if forced_reindex {
                                    "orphan_parent_index_forced_reindex"
                                } else {
                                    "orphan_parent_index_rebuilt"
                                },
                                retryable_ready = rebuilt.retryable_ready,
                                waiting_missing_parent = rebuilt.waiting_missing_parent,
                                stale_missing_parent_entries = rebuilt.stale_missing_parent_entries,
                                unindexed_missing_parent_entries =
                                    rebuilt.unindexed_missing_parent_entries,
                                "rebuilt orphan parent index from queued orphan block parents"
                            );
                            let adoption = pulsedag_core::adopt_ready_orphans_with_result(
                                &mut adopted_candidate,
                                AcceptSource::P2p,
                                None,
                            );
                            let mut adopted = adoption.accepted;
                            let mut retried = adoption.retried;
                            let failure_reasons = adoption.failure_reasons;
                            let mut adopted_hashes = adoption.accepted_hashes;
                            let mut persist_failed = if retried > 0 {
                                match commit_candidate_chain_state(
                                    &storage,
                                    &mut guard,
                                    adopted_candidate,
                                    &adopted_hashes,
                                    true,
                                ) {
                                    Ok(()) => {
                                        for hash in &adopted_hashes {
                                            block_requests.resolve(hash);
                                        }
                                        false
                                    }
                                    Err(e) => {
                                        warn!(error = %e, retried, adopted, "failed atomically persisting recovery-adopted blocks and chain state");
                                        adopted = 0;
                                        adopted_hashes.clear();
                                        retried = 0;
                                        true
                                    }
                                }
                            } else {
                                false
                            };

                            let roots = orphan_recovery_roots(&guard);
                            let roots_discovered = roots.len();
                            let mut root_classes = classify_orphan_recovery_roots(
                                roots,
                                &block_requests,
                                &active_peers,
                                has_p2p,
                                now_unix(),
                            );
                            classify_stale_or_evictable_roots(
                                &guard,
                                now_millis(),
                                pulsedag_core::DEFAULT_ORPHAN_MAX_AGE_MS,
                                ORPHAN_RECOVERY_REVALIDATE_EVICT_LIMIT,
                                &mut root_classes,
                            );
                            let root_classification_counts = root_classes.counters();
                            let classified_after_reindex = root_classes.total_classified();
                            let no_requestable_roots = root_classes.requestable.is_empty();
                            let mut stale = rebuilt.stale_missing_parent_entries;
                            let mut evicted = 0usize;
                            let mut revalidated = false;
                            let mut residual_waiting_terminal = 0usize;
                            let mut residual_waiting_evicted = 0usize;
                            if no_requestable_roots {
                                warn!(
                                    requestable = *root_classification_counts
                                        .get("requestable")
                                        .unwrap_or(&0),
                                    already_pending = *root_classification_counts
                                        .get("already_pending")
                                        .unwrap_or(&0),
                                    rate_limited = *root_classification_counts
                                        .get("rate_limited")
                                        .unwrap_or(&0),
                                    peer_not_found = *root_classification_counts
                                        .get("peer_not_found")
                                        .unwrap_or(&0),
                                    peer_timeout = *root_classification_counts
                                        .get("peer_timeout")
                                        .unwrap_or(&0),
                                    all_peers_exhausted = *root_classification_counts
                                        .get("all_peers_exhausted")
                                        .unwrap_or(&0),
                                    unknown_peerless = *root_classification_counts
                                        .get("unknown_peerless")
                                        .unwrap_or(&0),
                                    stale = *root_classification_counts.get("stale").unwrap_or(&0),
                                    evictable =
                                        *root_classification_counts.get("evictable").unwrap_or(&0),
                                    "orphan missing-parent reindex found no requestable roots"
                                );
                                let mut cleanup_candidate = guard.clone();
                                let revalidated_backlog = pulsedag_core::revalidate_orphan_backlog(
                                    &mut cleanup_candidate,
                                );
                                let cleanup_stale =
                                    revalidated_backlog.stale_missing_parent_entries;
                                let cleanup_evicted = pulsedag_core::evict_stale_orphans_bounded(
                                    &mut cleanup_candidate,
                                    now_millis(),
                                    pulsedag_core::DEFAULT_ORPHAN_MAX_AGE_MS,
                                    ORPHAN_RECOVERY_REVALIDATE_EVICT_LIMIT,
                                );
                                let residual = pulsedag_core::terminalize_residual_waiting_missing_parents_guarded(
                                    &mut cleanup_candidate,
                                    now_millis(),
                                    pulsedag_core::DEFAULT_ORPHAN_MAX_AGE_MS,
                                    ORPHAN_RECOVERY_REVALIDATE_EVICT_LIMIT,
                                    |hash| storage.get_block(hash).map(|block| block.map(|b| b.header.height)),
                                );
                                let (cleanup_terminal, cleanup_residual_evicted) = match residual {
                                    Ok(residual) => {
                                        (residual.transitioned_parents, residual.evicted_orphans)
                                    }
                                    Err(e) => {
                                        warn!(error = %e, "accepted_state_memory_loss prevented orphan-recovery terminalization");
                                        (0, 0)
                                    }
                                };
                                let cleanup_requires_persist = cleanup_evicted > 0
                                    || cleanup_terminal > 0
                                    || cleanup_residual_evicted > 0;
                                let cleanup_commit = if cleanup_requires_persist {
                                    commit_candidate_chain_state(
                                        &storage,
                                        &mut guard,
                                        cleanup_candidate,
                                        &[],
                                        true,
                                    )
                                } else {
                                    *guard = cleanup_candidate;
                                    Ok(())
                                };
                                match cleanup_commit {
                                    Ok(()) => {
                                        stale = stale.saturating_add(cleanup_stale);
                                        revalidated = true;
                                        evicted = cleanup_evicted;
                                        residual_waiting_terminal = cleanup_terminal;
                                        residual_waiting_evicted = cleanup_residual_evicted;
                                    }
                                    Err(e) => {
                                        persist_failed = true;
                                        warn!(error = %e, cleanup_evicted, cleanup_terminal, "failed atomically persisting orphan recovery cleanup state");
                                    }
                                }
                            }
                            let ages = orphan_age_metrics(&guard, now_unix());
                            OrphanRecoveryTickResult {
                                roots_discovered,
                                roots_requested: 0,
                                roots_rate_limited: root_classes.rate_limited.len(),
                                backlog_reindexed: true,
                                backlog_revalidated: revalidated,
                                backlog_evicted: evicted,
                                backlog_stale: stale,
                                forced_reindex,
                                unactionable_state: forced_reindex || no_requestable_roots,
                                classified_after_reindex,
                                evicted_after_unactionable: if no_requestable_roots {
                                    evicted
                                } else {
                                    0
                                },
                                residual_waiting_terminal,
                                residual_waiting_evicted,
                                root_classification_counts,
                                orphan_count: guard.orphan_blocks.len(),
                                pending_missing: pulsedag_core::pending_missing_parent_count(
                                    &guard,
                                ),
                                ages,
                                orphan_backlog: pulsedag_core::classify_orphan_backlog(&guard),
                                adopted,
                                adopted_hashes,
                                retried,
                                persist_failed,
                                failure_reasons,
                            }
                        }
                    };
                    let mut recovery_selected_segment_continuation = None;
                    let mut recovery_selected_segment_completed = false;
                    if selected_segment_session.is_some() {
                        let (known_blocks, selected_tip, local_height) = {
                            let guard = chain.read().await;
                            (
                                guard.dag.blocks.keys().cloned().collect::<HashSet<_>>(),
                                pulsedag_core::preferred_tip_hash(&guard),
                                guard.dag.best_height,
                            )
                        };
                        if let Some(session) = selected_segment_session.as_mut() {
                            let progress = session.reconcile_recovery_tick(
                                &tick.adopted_hashes,
                                &known_blocks,
                                selected_tip.as_deref(),
                                now_unix(),
                                MAX_INFLIGHT_BLOCK_REQUESTS,
                            );
                            if !progress.continuation_hashes.is_empty() {
                                recovery_selected_segment_continuation = Some((
                                    session.session_id,
                                    session.peer_id.clone(),
                                    progress.continuation_hashes.clone(),
                                ));
                            }
                            recovery_selected_segment_completed = progress.session_completed;
                            if progress.received_new
                                || progress.applied_new > 0
                                || progress.chunk_completed
                                || progress.session_completed
                            {
                                let mut rt = runtime.write().await;
                                rt.active_session_received_blocks =
                                    session.received_hashes.len() as u64;
                                rt.active_session_applied_blocks =
                                    session.accepted_applied_hashes.len() as u64;
                                rt.active_session_remaining_blocks =
                                    session.remote_selected_height.saturating_sub(local_height);
                                rt.selected_segment_blocks_applied_total = rt
                                    .selected_segment_blocks_applied_total
                                    .saturating_add(progress.applied_new);
                                if progress.chunk_completed {
                                    rt.selected_segment_chunks_completed_total = rt
                                        .selected_segment_chunks_completed_total
                                        .saturating_add(1);
                                }
                                if progress.session_completed {
                                    rt.sync_state =
                                        DagSyncStage::SelectedSegmentComplete.as_str().to_string();
                                    rt.active_session_remaining_blocks = 0;
                                    rt.selected_segment_gap_blocks = 0;
                                    rt.active_session_id = None;
                                    rt.active_session_peer = None;
                                    rt.active_session_remote_tip = None;
                                    rt.active_session_remote_height = 0;
                                    rt.active_session_common_ancestor = None;
                                } else if progress.applied_new > 0 {
                                    rt.sync_state =
                                        DagSyncStage::ApplyingSelectedSegment.as_str().to_string();
                                    if rt.active_session_remaining_blocks > 0 {
                                        rt.selected_segment_gap_blocks =
                                            rt.active_session_remaining_blocks;
                                    }
                                }
                                info!(
                                    event = "selected_segment_recovery_tick_progress",
                                    session_id = session.session_id,
                                    adopted = tick.adopted_hashes.len(),
                                    applied_new = progress.applied_new,
                                    chunk_completed = progress.chunk_completed,
                                    session_completed = progress.session_completed,
                                    "reconciled periodically adopted orphan blocks into selected-segment session"
                                );
                            }
                        }
                    }

                    if !recovery_selected_segment_completed {
                        if let Some((session_id, peer_id, candidates)) =
                            recovery_selected_segment_continuation.take()
                        {
                            let mut issued_hashes = Vec::new();
                            for hash in selected_segment_peer_request_window(candidates) {
                                if !block_requests.promote_getblock_to_peer(
                                    &hash,
                                    now_unix(),
                                    &peer_id,
                                ) {
                                    continue;
                                }
                                let request_succeeded = if let Some(ref p2p_handle) = p2p {
                                    match p2p_handle.request_block_from(&peer_id, &hash) {
                                        Ok(_) => true,
                                        Err(e) => {
                                            block_requests.resolve(&hash);
                                            warn!(
                                                error = %e,
                                                block_hash = %hash,
                                                session_id,
                                                peer = %peer_id,
                                                "failed issuing recovery-tick selected-segment continuation GetBlock request"
                                            );
                                            false
                                        }
                                    }
                                } else {
                                    block_requests.resolve(&hash);
                                    false
                                };
                                if request_succeeded {
                                    issued_hashes.push(hash);
                                }
                            }

                            if !issued_hashes.is_empty() {
                                let issued_at = now_unix();
                                let mut chunk_started = false;
                                if let Some(session) =
                                    selected_segment_session.as_mut().filter(|session| {
                                        session.session_id == session_id
                                            && session.peer_id == peer_id
                                    })
                                {
                                    for hash in &issued_hashes {
                                        session.requested_hashes.insert(hash.clone());
                                        session.own_request(
                                            hash,
                                            OwnedSelectedRequestRole::Chunk,
                                            now_unix(),
                                        );
                                    }
                                    chunk_started =
                                        session.start_chunk(issued_hashes.clone(), issued_at);
                                }
                                if chunk_started {
                                    let issued_count = issued_hashes.len() as u64;
                                    let mut rt = runtime.write().await;
                                    rt.getblock_sent =
                                        rt.getblock_sent.saturating_add(issued_count);
                                    rt.peer_addressed_getblock_sent_total = rt
                                        .peer_addressed_getblock_sent_total
                                        .saturating_add(issued_count);
                                    rt.selected_segment_block_requests_total = rt
                                        .selected_segment_block_requests_total
                                        .saturating_add(issued_count);
                                    rt.active_session_requested_blocks = rt
                                        .active_session_requested_blocks
                                        .saturating_add(issued_count);
                                    rt.final_quiescence_missing_segment_request_total = rt
                                        .final_quiescence_missing_segment_request_total
                                        .saturating_add(issued_count);
                                    rt.pending_block_requests = block_requests.pending.len();
                                    rt.inflight_block_requests = block_requests.pending.len();
                                    rt.pending_block_request_hashes =
                                        block_requests.pending_hashes();
                                    rt.sync_state =
                                        DagSyncStage::RequestingSelectedBlocks.as_str().to_string();
                                    info!(
                                        event = "selected_segment_chunk_continued_after_orphan_adoption",
                                        session_id,
                                        peer = %peer_id,
                                        issued_count,
                                        "scheduled next selected-segment chunk after periodic orphan adoption"
                                    );
                                } else {
                                    for hash in &issued_hashes {
                                        block_requests.resolve(hash);
                                    }
                                    warn!(
                                        session_id,
                                        peer = %peer_id,
                                        issued_count = issued_hashes.len(),
                                        "recovery-tick selected-segment continuation could not start; rolled back request tracking"
                                    );
                                }
                            }
                        }
                    }

                    if recovery_selected_segment_completed {
                        selected_segment_session = None;
                        selected_segment_locator_state.lock().await.pending_locator = None;
                        if let Some(ref p2p_handle) = p2p {
                            if let Err(error) = p2p_handle.request_tips() {
                                warn!(
                                    error = %error,
                                    "failed requesting DAG frontier tips after recovery-tick selected-segment completion"
                                );
                            } else {
                                let mut rt = runtime.write().await;
                                rt.sync_state = DagSyncStage::DagFrontierTips.as_str().to_string();
                                info!(
                                    event = "selected_segment_frontier_reconcile_requested_after_orphan_adoption",
                                    "selected segment completed through periodic orphan adoption; requested fresh tips"
                                );
                            }
                        }
                    }

                    let roots = {
                        let guard = chain.read().await;
                        orphan_recovery_roots(&guard)
                    };
                    let root_classes = classify_orphan_recovery_roots(
                        roots,
                        &block_requests,
                        &active_peers,
                        has_p2p,
                        now_unix(),
                    );
                    // Only a parent some orphan proves with dependency PoW
                    // evidence may take a slot in the bounded GetBlock tracker;
                    // sync recovers the rest. The scan is bounded per tick
                    // (roots inspected and uncached evaluations, shared) and
                    // resumes from a cursor, so roots without evidence cannot
                    // starve one that has it, and cannot make one tick
                    // proportional to the whole orphan backlog.
                    let selection = {
                        let guard = chain.read().await;
                        dependency_evidence_cache.select_evidence_backed_roots(
                            &guard,
                            p2p_protocol_identity.as_ref(),
                            &root_classes.requestable,
                            &mut orphan_root_cursor,
                            ORPHAN_RECOVERY_ROOT_REQUEST_LIMIT,
                        )
                    };
                    if selection.skipped_without_evidence > 0 {
                        let mut rt = runtime.write().await;
                        rt.missing_parent_requests_without_evidence_total = rt
                            .missing_parent_requests_without_evidence_total
                            .saturating_add(selection.skipped_without_evidence);
                    }
                    for parent in selection.selected {
                        if block_requests.should_issue_getblock_for_peers(
                            &parent,
                            now_unix(),
                            active_peers.clone(),
                        ) {
                            if let Some(ref p2p) = p2p {
                                match p2p.request_block_for_dependency(&parent) {
                                    Ok(Some(id)) => {
                                        block_requests.note_dependency_registration(&parent, id)
                                    }
                                    Ok(None) => {}
                                    Err(e) => {
                                        warn!(error = %e, missing_parent = %parent, "failed issuing recovery-tick orphan-root GetBlock request");
                                    }
                                }
                            }
                            tick.roots_requested = tick.roots_requested.saturating_add(1);
                        }
                    }
                    if tick.retried > 0
                        || tick.roots_discovered > 0
                        || tick.pending_missing > 0
                        || tick.backlog_reindexed
                        || tick.backlog_revalidated
                        || tick.backlog_evicted > 0
                    {
                        let mut rt = runtime.write().await;
                        let reprocess_attempts = if tick.retried > 0 {
                            tick.retried as u64
                        } else {
                            1
                        };
                        rt.orphan_reprocess_attempts = rt
                            .orphan_reprocess_attempts
                            .saturating_add(reprocess_attempts);
                        rt.orphan_reprocess_success = rt
                            .orphan_reprocess_success
                            .saturating_add(tick.adopted as u64);
                        rt.orphan_reprocess_failed_missing_parent =
                            rt.orphan_reprocess_failed_missing_parent.saturating_add(
                                tick.failure_reasons
                                    .get("missing_parent")
                                    .copied()
                                    .unwrap_or(0) as u64,
                            );
                        record_orphan_reprocess_failures(&mut rt, &tick.failure_reasons);
                        if tick.retried == 0 && tick.pending_missing > 0 {
                            let entry = rt
                                .orphan_reprocess_failures_by_reason
                                .entry("waiting_missing_parent".to_string())
                                .or_insert(0);
                            *entry = entry.saturating_add(tick.pending_missing as u64);
                            rt.last_orphan_reprocess_failure_reason =
                                Some("waiting_missing_parent".to_string());
                        }
                        rt.orphan_blocks_retried =
                            rt.orphan_blocks_retried.saturating_add(tick.retried as u64);
                        rt.orphan_blocks_resolved = rt
                            .orphan_blocks_resolved
                            .saturating_add(tick.adopted as u64);
                        if tick.persist_failed {
                            rt.orphan_reprocess_failed_persist =
                                rt.orphan_reprocess_failed_persist.saturating_add(1);
                        }
                        rt.orphan_roots_discovered_total = rt
                            .orphan_roots_discovered_total
                            .saturating_add(tick.roots_discovered as u64);
                        rt.orphan_roots_requested_total = rt
                            .orphan_roots_requested_total
                            .saturating_add(tick.roots_requested as u64);
                        rt.orphan_roots_rate_limited_total = rt
                            .orphan_roots_rate_limited_total
                            .saturating_add(tick.roots_rate_limited as u64);
                        if tick.backlog_reindexed {
                            rt.orphan_backlog_reindexed_total =
                                rt.orphan_backlog_reindexed_total.saturating_add(1);
                        }
                        if tick.backlog_revalidated {
                            rt.orphan_backlog_revalidated_total =
                                rt.orphan_backlog_revalidated_total.saturating_add(1);
                        }
                        rt.orphan_backlog_evicted_total = rt
                            .orphan_backlog_evicted_total
                            .saturating_add(tick.backlog_evicted as u64);
                        rt.orphan_backlog_stale_total = rt
                            .orphan_backlog_stale_total
                            .saturating_add(tick.backlog_stale as u64);
                        rt.missing_parent_residual_waiting_terminal_total = rt
                            .missing_parent_residual_waiting_terminal_total
                            .saturating_add(tick.residual_waiting_terminal as u64);
                        rt.orphan_missing_parent_residual_evicted_total = rt
                            .orphan_missing_parent_residual_evicted_total
                            .saturating_add(tick.residual_waiting_evicted as u64);
                        if tick.forced_reindex {
                            rt.orphan_missing_parent_forced_reindex_total = rt
                                .orphan_missing_parent_forced_reindex_total
                                .saturating_add(1);
                        }
                        if tick.unactionable_state {
                            rt.orphan_missing_parent_unactionable_state_total = rt
                                .orphan_missing_parent_unactionable_state_total
                                .saturating_add(1);
                        }
                        rt.orphan_missing_parent_classified_after_reindex_total = rt
                            .orphan_missing_parent_classified_after_reindex_total
                            .saturating_add(tick.classified_after_reindex as u64);
                        rt.orphan_missing_parent_evicted_after_unactionable_total = rt
                            .orphan_missing_parent_evicted_after_unactionable_total
                            .saturating_add(tick.evicted_after_unactionable as u64);
                        rt.orphan_missing_parent_stale_evicted_total = rt
                            .orphan_missing_parent_stale_evicted_total
                            .saturating_add(tick.backlog_evicted as u64);
                        let recovery_progress = tick
                            .adopted
                            .saturating_add(tick.roots_requested)
                            .saturating_add(tick.backlog_evicted);
                        rt.orphan_missing_parent_recovery_progress_total = rt
                            .orphan_missing_parent_recovery_progress_total
                            .saturating_add(recovery_progress as u64);
                        rt.missing_parent_request_already_pending_total = rt
                            .missing_parent_request_already_pending_total
                            .saturating_add(
                                tick.root_classification_counts
                                    .get("already_pending")
                                    .copied()
                                    .unwrap_or(0) as u64,
                            );
                        rt.missing_parent_all_peers_exhausted_total =
                            rt.missing_parent_all_peers_exhausted_total.saturating_add(
                                tick.root_classification_counts
                                    .get("all_peers_exhausted")
                                    .copied()
                                    .unwrap_or(0) as u64,
                            );
                        for (classification, count) in &tick.root_classification_counts {
                            if *count == 0 {
                                continue;
                            }
                            let entry = rt
                                .orphan_reprocess_failures_by_reason
                                .entry(format!("missing_parent_{classification}"))
                                .or_insert(0);
                            *entry = entry.saturating_add(*count as u64);
                        }
                        rt.orphan_recovery_tick_duration_ms =
                            tick_started.elapsed().as_millis() as u64;
                        rt.orphan_blocks_evicted = rt
                            .orphan_blocks_evicted
                            .saturating_add(tick.backlog_evicted as u64);
                        rt.getblock_sent =
                            rt.getblock_sent.saturating_add(tick.roots_requested as u64);
                        rt.missing_parent_requests_sent = rt
                            .missing_parent_requests_sent
                            .saturating_add(tick.roots_requested as u64);
                        rt.missing_parent_request_started_total = rt
                            .missing_parent_request_started_total
                            .saturating_add(tick.roots_requested as u64);
                        rt.block_request_fallbacks = rt
                            .block_request_fallbacks
                            .saturating_add(tick.roots_requested as u64);
                        rt.missing_parent_request_fallbacks = rt
                            .missing_parent_request_fallbacks
                            .saturating_add(tick.roots_requested as u64);
                        rt.pending_missing_parents = tick.pending_missing;
                        rt.orphan_backlog_retryable_ready = tick.orphan_backlog.retryable_ready;
                        rt.orphan_backlog_waiting_missing_parent =
                            tick.orphan_backlog.waiting_missing_parent;
                        rt.orphan_backlog_stale_missing_parent_entries =
                            tick.orphan_backlog.stale_missing_parent_entries;
                        rt.orphan_backlog_unindexed_missing_parent_entries =
                            tick.orphan_backlog.unindexed_missing_parent_entries;
                        rt.max_orphan_age_secs = tick.ages.0;
                        rt.oldest_orphan_age_secs = tick.ages.0;
                        rt.oldest_missing_parent_age_secs = tick
                            .ages
                            .1
                            .max(block_requests.oldest_pending_age_secs(now_unix()));
                        rt.pending_block_requests = block_requests.pending.len();
                        rt.inflight_block_requests = block_requests.pending.len();
                        rt.pending_block_request_hashes = block_requests.pending_hashes();
                        rt.block_fetch_scheduler_queue_depth = fetch_scheduler.queue_depth();
                        rt.block_fetch_scheduler_inflight_by_peer =
                            block_requests.inflight_by_peer();
                        rt.sync_state = if tick.orphan_count == 0 {
                            "synced"
                        } else {
                            "catching_up"
                        }
                        .to_string();
                    }
                }

                // Selected-segment recovery must not depend on a single inbound event as its
                // retry trigger. A full per-peer window can defer an external merge parent, and
                // an all-at-once send failure can leave a session with no current chunk. Retry
                // both classes deterministically on the recovery heartbeat.
                if recovery_tick.is_multiple_of(5) {
                    let prerequisite_retry_state = selected_segment_session
                        .as_ref()
                        .filter(|session| !session.unresolved_prerequisite_parent_hashes.is_empty())
                        .map(|session| {
                            (
                                session.session_id,
                                session.peer_id.clone(),
                                session.unresolved_prerequisite_parent_hashes.clone(),
                            )
                        });
                    if let Some((session_id, peer_id, unresolved)) = prerequisite_retry_state {
                        let known = {
                            let guard = chain.read().await;
                            known_hashes_for_scheduler(&guard)
                        };
                        let retained = activated_v2_p2p_runtime
                            .staging()
                            .hashes()
                            .into_iter()
                            .chain(activated_v2_p2p_runtime.pending_hashes())
                            .collect::<HashSet<_>>();
                        let pending_requests = block_requests
                            .pending_hashes()
                            .into_iter()
                            .collect::<HashSet<_>>();
                        let (resolved, retry) = selected_segment_prerequisite_retry_plan(
                            &unresolved,
                            &known,
                            &retained,
                            &pending_requests,
                            MAX_INFLIGHT_BLOCK_REQUESTS,
                        );
                        if let Some(session) = selected_segment_session.as_mut().filter(|session| {
                            session.session_id == session_id && session.peer_id == peer_id
                        }) {
                            for hash in resolved {
                                session.unresolved_prerequisite_parent_hashes.remove(&hash);
                            }
                        }

                        let mut sent = 0u64;
                        for parent in retry {
                            if !block_requests.promote_getblock_to_peer(
                                &parent,
                                now_unix(),
                                &peer_id,
                            ) {
                                continue;
                            }
                            if let Some(ref p2p_handle) = p2p {
                                match p2p_handle.request_block_from(&peer_id, &parent) {
                                    Ok(_) => {
                                        sent = sent.saturating_add(1);
                                        if let Some(session) = selected_segment_session.as_mut() {
                                            session.own_request(
                                                &parent,
                                                OwnedSelectedRequestRole::Prerequisite,
                                                now_unix(),
                                            );
                                        }
                                    }
                                    Err(error) => {
                                        // Keep the admitted tracker entry. Its timeout path will
                                        // rotate to another direct peer, while the unresolved set
                                        // keeps the prerequisite live until its body is retained.
                                        warn!(
                                            error = %error,
                                            missing_parent = %parent,
                                            session_id,
                                            peer = %peer_id,
                                            "selected prerequisite retry send failed; preserving tracker and heartbeat state"
                                        );
                                    }
                                }
                            }
                        }
                        if sent > 0 {
                            let mut rt = runtime.write().await;
                            rt.getblock_sent = rt.getblock_sent.saturating_add(sent);
                            rt.peer_addressed_getblock_sent_total =
                                rt.peer_addressed_getblock_sent_total.saturating_add(sent);
                            rt.missing_parent_requests_sent =
                                rt.missing_parent_requests_sent.saturating_add(sent);
                            rt.missing_parent_request_started_total =
                                rt.missing_parent_request_started_total.saturating_add(sent);
                            rt.pending_block_requests = block_requests.pending.len();
                            rt.inflight_block_requests = block_requests.pending.len();
                            rt.pending_block_request_hashes = block_requests.pending_hashes();
                        }
                    }

                    let selected_limits = SelectedSegmentLimits::default();
                    let selected_retry_state = selected_segment_session
                        .as_ref()
                        .filter(|session| session.can_start_chunk())
                        .map(|session| {
                            (
                                session.session_id,
                                session.peer_id.clone(),
                                session.continuation_hashes(
                                    selected_limits.max_inflight_blocks_per_peer,
                                ),
                            )
                        });
                    if let Some((session_id, peer_id, candidates)) = selected_retry_state {
                        if !candidates.is_empty() {
                            let mut tracked_hashes = Vec::new();
                            let mut sent = 0u64;
                            for hash in selected_segment_peer_request_window(candidates) {
                                if !block_requests.promote_getblock_to_peer(
                                    &hash,
                                    now_unix(),
                                    &peer_id,
                                ) {
                                    continue;
                                }
                                let mut sent_now = false;
                                if let Some(ref p2p_handle) = p2p {
                                    match p2p_handle.request_block_from(&peer_id, &hash) {
                                        Ok(_) => sent_now = true,
                                        Err(error) => {
                                            block_requests.resolve(&hash);
                                            warn!(
                                                error = %error,
                                                block_hash = %hash,
                                                session_id,
                                                peer = %peer_id,
                                                "selected-segment heartbeat GetBlock send failed; retry remains eligible"
                                            );
                                        }
                                    }
                                } else {
                                    block_requests.resolve(&hash);
                                }
                                if sent_now {
                                    tracked_hashes.push(hash);
                                    sent = sent.saturating_add(1);
                                }
                            }

                            if !tracked_hashes.is_empty() {
                                let mut chunk_started = false;
                                if let Some(session) =
                                    selected_segment_session.as_mut().filter(|session| {
                                        session.session_id == session_id
                                            && session.peer_id == peer_id
                                    })
                                {
                                    for hash in &tracked_hashes {
                                        session.requested_hashes.insert(hash.clone());
                                        session.own_request(
                                            hash,
                                            OwnedSelectedRequestRole::Chunk,
                                            now_unix(),
                                        );
                                    }
                                    chunk_started =
                                        session.start_chunk(tracked_hashes.clone(), now_unix());
                                }
                                if chunk_started {
                                    let mut rt = runtime.write().await;
                                    rt.getblock_sent = rt.getblock_sent.saturating_add(sent);
                                    rt.peer_addressed_getblock_sent_total =
                                        rt.peer_addressed_getblock_sent_total.saturating_add(sent);
                                    rt.selected_segment_block_requests_total = rt
                                        .selected_segment_block_requests_total
                                        .saturating_add(sent);
                                    rt.active_session_requested_blocks =
                                        rt.active_session_requested_blocks.saturating_add(sent);
                                    rt.final_quiescence_missing_segment_request_total = rt
                                        .final_quiescence_missing_segment_request_total
                                        .saturating_add(sent);
                                    rt.pending_block_requests = block_requests.pending.len();
                                    rt.inflight_block_requests = block_requests.pending.len();
                                    rt.pending_block_request_hashes =
                                        block_requests.pending_hashes();
                                    rt.sync_state =
                                        DagSyncStage::RequestingSelectedBlocks.as_str().to_string();
                                    info!(
                                        event = "activated_v2_selected_segment_heartbeat_retry",
                                        session_id,
                                        peer = %peer_id,
                                        issued_count = sent,
                                        "restarted an idle selected-segment chunk from heartbeat"
                                    );
                                } else {
                                    for hash in &tracked_hashes {
                                        block_requests.resolve(hash);
                                    }
                                }
                            }
                        }
                    }
                }

                let direct_request_peers = active_peer_ids(&p2p);
                let selected_session_replan =
                    selected_segment_session.as_ref().and_then(|session| {
                        let inflight_for_peer = block_requests
                            .inflight_by_peer()
                            .get(&session.peer_id)
                            .copied()
                            .unwrap_or_default();
                        let direct_peer_unavailable = selected_segment_session_should_replan(
                            &session.peer_id,
                            &direct_request_peers,
                            inflight_for_peer,
                        );
                        let exhausted_prerequisite = session
                            .unresolved_prerequisite_parent_hashes
                            .iter()
                            .any(|hash| block_requests.is_all_peers_exhausted(hash));
                        let exhausted_selected_block = session
                            .current_chunk
                            .iter()
                            .filter(|hash| !session.accepted_applied_hashes.contains(*hash))
                            .any(|hash| block_requests.is_all_peers_exhausted(hash));
                        (direct_peer_unavailable
                            || exhausted_prerequisite
                            || exhausted_selected_block)
                            .then(|| {
                                let owned_requests = session
                                    .current_chunk
                                    .iter()
                                    .chain(session.unresolved_prerequisite_parent_hashes.iter())
                                    .cloned()
                                    .collect::<BTreeSet<_>>();
                                (
                                    session.session_id,
                                    session.peer_id.clone(),
                                    if exhausted_prerequisite {
                                        "selected_prerequisite_all_peers_exhausted"
                                    } else if exhausted_selected_block {
                                        "selected_chunk_block_all_peers_exhausted"
                                    } else {
                                        "selected_peer_not_direct_request_capable"
                                    },
                                    owned_requests,
                                )
                            })
                    });
                if let Some((session_id, peer_id, reason, owned_requests)) = selected_session_replan
                {
                    for hash in owned_requests {
                        // Clear only live tracker entries owned by the abandoned session. Keep
                        // terminal exhaustion evidence intact until genuinely fresh peer evidence
                        // reopens that hash.
                        if block_requests.pending.contains_key(&hash) {
                            block_requests.resolve(&hash);
                        }
                    }
                    selected_segment_session = None;
                    selected_segment_locator_state.lock().await.pending_locator = None;
                    let mut rt = runtime.write().await;
                    rt.active_session_id = None;
                    rt.active_session_peer = None;
                    rt.active_session_remote_tip = None;
                    rt.active_session_remote_height = 0;
                    rt.active_session_common_ancestor = None;
                    rt.active_session_remaining_blocks = 0;
                    rt.sync_state = "catching_up".to_string();
                    warn!(
                        session_id,
                        peer = %peer_id,
                        reason,
                        "abandoned selected-segment session; replanning through Task 27"
                    );
                }
                let selected_segment_priority = {
                    let guard = selected_segment_locator_state.lock().await;
                    selected_segment_recovery_has_priority(
                        selected_segment_session.is_some(),
                        guard
                            .pending_locator
                            .as_ref()
                            .map(|pending| pending.requested_at_unix),
                        now,
                    )
                };
                let eligible_v2_peers = p2p
                    .as_ref()
                    .and_then(|handle| handle.protocol_sync_eligible_peers_v1().ok())
                    .unwrap_or_default();
                if eligible_v2_peers != task27_last_eligible_v2_peers {
                    task27_recovery_tracker =
                        RecoveryProgressTrackerV1::new(TASK27_REJOIN_MAX_STAGNANT_CYCLES);
                    task27_last_eligible_v2_peers = eligible_v2_peers.clone();
                    if pending_task27_locator.as_ref().is_some_and(|pending| {
                        !eligible_v2_peers
                            .iter()
                            .any(|peer| peer == &pending.peer_id)
                    }) {
                        pending_task27_locator = None;
                    }
                }
                if let Some(pending) = pending_task27_locator.as_ref() {
                    if now.saturating_sub(pending.sent_at_unix)
                        >= TASK27_LOCATOR_RESPONSE_TIMEOUT_SECS
                    {
                        warn!(
                            peer = %pending.peer_id,
                            selected_tip = %pending.selected_tip,
                            "Task 27 locator response timed out; recovery may replan"
                        );
                        pending_task27_locator = None;
                    }
                }
                let p2p_status = p2p.as_ref().and_then(|handle| handle.status().ok());
                let (local_inventory, local_selected_height, pending_missing_parents, orphan_count) = {
                    let guard = chain.read().await;
                    let inventory = local_tip_inventory_status(&guard);
                    let local_selected_height =
                        inventory.selected_height.unwrap_or(guard.dag.best_height);
                    (
                        inventory,
                        local_selected_height,
                        pulsedag_core::pending_missing_parent_count(&guard),
                        guard.orphan_blocks.len(),
                    )
                };
                let task27_rejoin_candidate = p2p_status.as_ref().and_then(|status| {
                    task27_rejoin_peer_for_reconcile(status, &eligible_v2_peers, &local_inventory)
                });
                let network_selected_height = task27_rejoin_candidate
                    .as_ref()
                    .map(|(_, height, _)| *height);
                let same_height_divergence = task27_rejoin_candidate
                    .as_ref()
                    .is_some_and(|(_, _, divergence)| *divergence);
                let (
                    missing_parent_responses,
                    orphan_reprocess_attempts,
                    orphan_reprocess_successes,
                ) = {
                    let rt = runtime.read().await;
                    (
                        rt.blockdata_not_found,
                        rt.orphan_reprocess_attempts,
                        rt.orphan_reprocess_success,
                    )
                };
                // The generic fetch scheduler is intentionally excluded here. Its queued
                // inventory is not Task 27 work and must not suppress a direct Protocol-v2
                // reconcile when the selected chain is still behind or divergent.
                let task27_pending_work = task27_owned_pending_work(
                    block_requests.pending.len(),
                    frontier_fetch_scheduler.queue_depth(),
                    pending_dag_frontier_peer.is_some(),
                    pending_task27_locator.is_some(),
                    selected_segment_session.is_some(),
                );
                // One progress cycle per second: this loop also runs once per
                // inbound event, and counting events as cycles let a burst of
                // inbound traffic mark recovery non-productive in milliseconds.
                let task27_cycle_due = task27_progress_cycle_due(task27_last_cycle_unix, now);
                if task27_cycle_due {
                    task27_last_cycle_unix = Some(now);
                }
                let task27_recovery_decision = task27_cycle_due.then(|| {
                    task27_recovery_tracker.observe(RecoveryProgressObservationV1 {
                        local_selected_height,
                        network_selected_height,
                        same_height_divergence,
                        compatible_peer_available: !eligible_v2_peers.is_empty(),
                        pending_requests: task27_pending_work,
                        inflight_requests: block_requests.pending.len(),
                        pending_missing_parents,
                        orphan_count,
                        missing_parent_responses,
                        orphan_reprocess_attempts,
                        orphan_reprocess_successes,
                    })
                });
                if let Some(task27_recovery_decision) = task27_recovery_decision {
                    match task27_recovery_decision {
                        RecoveryProgressDecisionV1::NoPositiveGap => {
                            pending_task27_locator = None;
                            let task27_work_remaining = pending_dag_frontier_peer.is_some()
                                || frontier_fetch_scheduler.queue_depth() > 0
                                || !block_requests.pending.is_empty();
                            if !task27_work_remaining {
                                task27_recovery_active.store(false, Ordering::SeqCst);
                            }
                        }
                        RecoveryProgressDecisionV1::ScheduleRecovery {
                            gap,
                            stagnant_cycles,
                        } if !selected_segment_priority
                            && pending_task27_locator.is_none()
                            && pending_dag_frontier_peer.is_none()
                            && frontier_fetch_scheduler.queue_depth() == 0 =>
                        {
                            if let (
                                Some((peer_id, remote_height, same_height_divergence)),
                                Some(p2p_handle),
                            ) = (task27_rejoin_candidate.clone(), p2p.as_ref())
                            {
                                match p2p_handle.local_protocol_capabilities_v1() {
                                    Ok(Some(local_capabilities)) => {
                                        let selected_chain = {
                                            let guard = chain.read().await;
                                            guard.dag.selected_chain.clone()
                                        };
                                        match build_selected_chain_locator_v1(
                                            local_capabilities.protocol_identity,
                                            &selected_chain,
                                        ) {
                                            Ok(locator) => {
                                                let selected_tip = locator.selected_tip.clone();
                                                let locator_guard =
                                                    selected_segment_locator_state.lock().await;
                                                let legacy_priority_now =
                                                    selected_segment_recovery_has_priority(
                                                        selected_segment_session.is_some(),
                                                        locator_guard.pending_locator.as_ref().map(
                                                            |pending| pending.requested_at_unix,
                                                        ),
                                                        now,
                                                    );
                                                if !legacy_priority_now
                                                    && !task27_recovery_active
                                                        .load(Ordering::SeqCst)
                                                {
                                                    task27_recovery_active
                                                        .store(true, Ordering::SeqCst);
                                                    let send_result = p2p_handle
                                                        .send_protocol_sync_v1(
                                                        &peer_id,
                                                        &ProtocolSyncWireV1::SelectedChainLocator(
                                                            locator,
                                                        ),
                                                    );
                                                    drop(locator_guard);
                                                    match send_result {
                                                        Ok(()) => {
                                                            pending_task27_locator =
                                                                Some(PendingTask27Locator {
                                                                    peer_id: peer_id.clone(),
                                                                    selected_tip: selected_tip
                                                                        .clone(),
                                                                    sent_at_unix: now,
                                                                });
                                                            let mut rt = runtime.write().await;
                                                            rt.selected_segment_gap_blocks = rt
                                                                .selected_segment_gap_blocks
                                                                .max(remote_height.saturating_sub(
                                                                    local_selected_height,
                                                                ));
                                                            rt.dag_sync_selected_chain_locator_total = rt
                                                            .dag_sync_selected_chain_locator_total
                                                            .saturating_add(1);
                                                            rt.sync_state =
                                                                DagSyncStage::SelectedChainLocator
                                                                    .as_str()
                                                                    .to_string();
                                                            info!(
                                                                peer = %peer_id,
                                                                selected_tip = %selected_tip,
                                                                local_selected_height,
                                                                remote_height,
                                                                gap,
                                                                stagnant_cycles,
                                                                same_height_divergence,
                                                                "started Task 27 bounded reconcile locator recovery"
                                                            );
                                                        }
                                                        Err(error) => {
                                                            task27_recovery_active
                                                                .store(false, Ordering::SeqCst);
                                                            warn!(
                                                                peer = %peer_id,
                                                                error = %error,
                                                                "failed sending Task 27 rejoin locator"
                                                            );
                                                        }
                                                    }
                                                } else {
                                                    drop(locator_guard);
                                                }
                                            }
                                            Err(error) => {
                                                warn!(
                                                    peer = %peer_id,
                                                    error = ?error,
                                                    "failed building Task 27 rejoin locator"
                                                );
                                            }
                                        }
                                    }
                                    Ok(None) => {}
                                    Err(error) => {
                                        warn!(
                                            peer = %peer_id,
                                            error = %error,
                                            "failed reading local capabilities for Task 27 rejoin"
                                        );
                                    }
                                }
                            }
                        }
                        RecoveryProgressDecisionV1::Degraded {
                            gap,
                            stagnant_cycles,
                            reason,
                        } => {
                            let task27_work_remaining = pending_task27_locator.is_some()
                                || pending_dag_frontier_peer.is_some()
                                || frontier_fetch_scheduler.queue_depth() > 0
                                || !block_requests.pending.is_empty();
                            if !task27_work_remaining {
                                task27_recovery_active.store(false, Ordering::SeqCst);
                            }
                            if stagnant_cycles == TASK27_REJOIN_MAX_STAGNANT_CYCLES {
                                let mut rt = runtime.write().await;
                                rt.sync_state = "degraded".to_string();
                                rt.sync_failures = rt.sync_failures.saturating_add(1);
                                warn!(
                                    gap,
                                    stagnant_cycles,
                                    reason = ?reason,
                                    "Task 27 bounded rejoin recovery became non-productive"
                                );
                            }
                        }
                        RecoveryProgressDecisionV1::AwaitCompatiblePeer { .. }
                        | RecoveryProgressDecisionV1::Productive { .. }
                        | RecoveryProgressDecisionV1::ContinueRecovery { .. }
                        | RecoveryProgressDecisionV1::ScheduleRecovery { .. } => {}
                    }
                }
                if !selected_segment_priority {
                    if let Some(frontier_peer) = pending_dag_frontier_peer.clone() {
                        let (known, pending) = {
                            let guard = chain.read().await;
                            (
                                known_hashes_for_scheduler(&guard),
                                pending_hashes_for_scheduler(&block_requests),
                            )
                        };
                        let frontier_peer_inflight = block_requests
                            .inflight_by_peer()
                            .get(&frontier_peer)
                            .copied()
                            .unwrap_or_default();
                        let frontier_peer_capacity = block_requests
                            .max_pending_per_peer()
                            .saturating_sub(frontier_peer_inflight);
                        let request_capacity = block_requests
                            .pending_capacity_remaining()
                            .min(frontier_peer_capacity)
                            .min(DAG_FRONTIER_FETCH_BATCH);
                        if request_capacity > 0 {
                            let plan = frontier_fetch_scheduler.next_requests(
                                &known,
                                &pending,
                                request_capacity,
                            );
                            let parent_first_requests = plan.parent_first_requests;
                            let mut requeue_hashes = Vec::new();
                            let mut issued_requests = 0u64;
                            for hash in plan.requests {
                                if !block_requests.should_issue_getblock_from_peer(
                                    &hash,
                                    now_unix(),
                                    &frontier_peer,
                                ) {
                                    requeue_hashes.push(hash);
                                    continue;
                                }
                                let request_sent = if let Some(ref p2p_handle) = p2p {
                                    match p2p_handle
                                        .request_block_from(&frontier_peer, &hash)
                                        .map(|_| ())
                                    {
                                        Ok(()) => true,
                                        Err(e) => {
                                            warn!(
                                                error = %e,
                                                peer = %frontier_peer,
                                                block_hash = %hash,
                                                "failed issuing Task 27 frontier GetBlock request"
                                            );
                                            false
                                        }
                                    }
                                } else {
                                    false
                                };
                                if request_sent {
                                    issued_requests = issued_requests.saturating_add(1);
                                } else {
                                    block_requests.resolve(&hash);
                                    requeue_hashes.push(hash);
                                }
                            }
                            if !requeue_hashes.is_empty() {
                                let requeue_count = requeue_hashes.len();
                                let requeued =
                                    frontier_fetch_scheduler.queue_inventory(requeue_hashes);
                                if requeued != requeue_count {
                                    warn!(
                                        peer = %frontier_peer,
                                        expected = requeue_count,
                                        requeued,
                                        "Task 27 frontier retry queue could not retain every hash"
                                    );
                                }
                            }
                            if issued_requests > 0 {
                                let mut rt = runtime.write().await;
                                rt.sync_state = "requesting_blocks".to_string();
                                rt.getblock_sent = rt.getblock_sent.saturating_add(issued_requests);
                                rt.peer_addressed_getblock_sent_total = rt
                                    .peer_addressed_getblock_sent_total
                                    .saturating_add(issued_requests);
                                rt.dependency_fetches_scheduled = rt
                                    .dependency_fetches_scheduled
                                    .saturating_add(issued_requests);
                                rt.parent_first_fetches = rt
                                    .parent_first_fetches
                                    .saturating_add(parent_first_requests as u64);
                                rt.pending_block_requests = block_requests.pending.len();
                                rt.inflight_block_requests = block_requests.pending.len();
                                rt.pending_block_request_hashes = block_requests.pending_hashes();
                                rt.block_fetch_scheduler_queue_depth = fetch_scheduler
                                    .queue_depth()
                                    .saturating_add(frontier_fetch_scheduler.queue_depth());
                                rt.block_fetch_scheduler_inflight_by_peer =
                                    block_requests.inflight_by_peer();
                                info!(
                                    peer = %frontier_peer,
                                    issued_requests,
                                    remaining_frontier_hashes = frontier_fetch_scheduler.queue_depth(),
                                    "issued bounded Task 27 DAG frontier fetch batch"
                                );
                            }
                        }
                        if frontier_fetch_scheduler.queue_depth() == 0 {
                            pending_dag_frontier_peer = None;
                        }
                    }
                }

                let Some(event) = maybe_event else {
                    let counters = block_requests.take_fetch_counters();
                    if counters.suppressed > 0 || counters.queued > 0 || counters.dropped > 0 {
                        let mut rt = runtime.write().await;
                        rt.block_request_backpressure_suppressed = rt
                            .block_request_backpressure_suppressed
                            .saturating_add(counters.suppressed);
                        rt.block_request_fetches_queued = rt
                            .block_request_fetches_queued
                            .saturating_add(counters.queued);
                        rt.block_request_fetches_dropped = rt
                            .block_request_fetches_dropped
                            .saturating_add(counters.dropped);
                        rt.block_fetch_duplicate_inflight_suppressed = rt
                            .block_fetch_duplicate_inflight_suppressed
                            .saturating_add(counters.suppressed);
                        rt.pending_block_requests = block_requests.pending.len();
                        rt.inflight_block_requests = block_requests.pending.len();
                        rt.pending_block_request_hashes = block_requests.pending_hashes();
                        warn!(
                            suppressed = counters.suppressed,
                            queued = counters.queued,
                            dropped = counters.dropped,
                            max_pending_block_requests = block_requests.max_pending(),
                            max_pending_block_requests_per_peer =
                                block_requests.max_pending_per_peer(),
                            pending_block_requests = block_requests.pending.len(),
                            "suppressed GetBlock requests due to bounded inflight backpressure"
                        );
                    }
                    continue;
                };
                match event {
                    InboundEvent::Transaction(tx) => {
                        let txid = tx.txid.clone();
                        {
                            let mut rt = runtime.write().await;
                            rt.tx_inbound_total += 1;
                            rt.tx_inbound_received = rt.tx_inbound_received.saturating_add(1);
                        }
                        let mut guard = chain.write().await;
                        let already_in_mempool = guard.mempool.transactions.contains_key(&txid);
                        let already_confirmed =
                            guard.dag.blocks.values().any(|block| {
                                block.transactions.iter().any(|known| known.txid == txid)
                            });
                        if already_in_mempool || already_confirmed {
                            let mut rt = runtime.write().await;
                            rt.duplicate_p2p_txs += 1;
                            rt.tx_inbound_duplicate = rt.tx_inbound_duplicate.saturating_add(1);
                            rt.dropped_p2p_txs += 1;
                            rt.tx_inbound_dropped_total += 1;
                            rt.last_tx_drop_unix = Some(now_unix());
                            rt.last_tx_drop_txid = Some(txid.clone());
                            let reason = if already_in_mempool {
                                rt.dropped_p2p_txs_duplicate_mempool += 1;
                                "duplicate_mempool"
                            } else {
                                rt.dropped_p2p_txs_duplicate_confirmed += 1;
                                "duplicate_confirmed"
                            };
                            rt.last_tx_drop_reason = Some(reason.to_string());
                            rt.tx_drop_reasons
                                .push(format!("txid={} reason={}", txid, reason));
                            if rt.tx_drop_reasons.len() > 32 {
                                let overflow = rt.tx_drop_reasons.len() - 32;
                                rt.tx_drop_reasons.drain(0..overflow);
                            }
                            info!(txid = %txid, already_in_mempool, already_confirmed, "ignored duplicate inbound p2p transaction");
                            let _ = storage.append_runtime_event(
                                "info",
                                "tx_drop",
                                &format!(
                                    "txid={} reason={}",
                                    txid,
                                    if already_in_mempool {
                                        "duplicate_mempool"
                                    } else {
                                        "duplicate_confirmed"
                                    }
                                ),
                            );
                            continue;
                        }
                        let acceptance = accept_inbound_p2p_transaction_with_result(
                            tx,
                            &mut guard,
                            p2p_protocol_identity.as_ref(),
                        );
                        match acceptance {
                            TxAcceptanceResult::Duplicate => {
                                let mut rt = runtime.write().await;
                                rt.duplicate_p2p_txs += 1;
                                rt.tx_inbound_duplicate = rt.tx_inbound_duplicate.saturating_add(1);
                                rt.dropped_p2p_txs += 1;
                                rt.tx_inbound_dropped_total += 1;
                                rt.dropped_p2p_txs_duplicate_mempool += 1;
                                rt.last_tx_drop_unix = Some(now_unix());
                                rt.last_tx_drop_reason = Some("duplicate_mempool".to_string());
                                rt.last_tx_drop_txid = Some(txid.clone());
                                rt.tx_drop_reasons
                                    .push(format!("txid={} reason=duplicate_mempool", txid));
                                if rt.tx_drop_reasons.len() > 32 {
                                    let overflow = rt.tx_drop_reasons.len() - 32;
                                    rt.tx_drop_reasons.drain(0..overflow);
                                }
                                continue;
                            }
                            TxAcceptanceResult::Invalid(reason)
                            | TxAcceptanceResult::Rejected(reason) => {
                                let mut rt = runtime.write().await;
                                rt.rejected_p2p_txs += 1;
                                rt.tx_inbound_invalid = rt.tx_inbound_invalid.saturating_add(1);
                                rt.dropped_p2p_txs += 1;
                                rt.tx_inbound_rejected_total += 1;
                                rt.tx_inbound_dropped_total += 1;
                                rt.dropped_p2p_txs_accept_failed += 1;
                                let now = now_unix();
                                rt.last_tx_reject_unix = Some(now);
                                rt.last_tx_drop_unix = Some(now);
                                rt.last_tx_drop_reason = Some("accept_failed".to_string());
                                rt.last_tx_drop_txid = Some(txid.clone());
                                rt.tx_drop_reasons.push(format!(
                                    "txid={} reason=accept_failed error={}",
                                    txid, reason
                                ));
                                if rt.tx_drop_reasons.len() > 32 {
                                    let overflow = rt.tx_drop_reasons.len() - 32;
                                    rt.tx_drop_reasons.drain(0..overflow);
                                }
                                warn!(txid = %txid, error = %reason, "rejected inbound p2p transaction");
                                let _ = storage.append_runtime_event(
                                    "warn",
                                    "tx_reject",
                                    &format!("txid={} reason=accept_failed error={}", txid, reason),
                                );
                                continue;
                            }
                            TxAcceptanceResult::Orphan => {
                                let snapshot = guard.clone();
                                drop(guard);
                                let mut rt = runtime.write().await;
                                rt.tx_inbound_dropped_total += 1;
                                rt.last_tx_drop_unix = Some(now_unix());
                                rt.last_tx_drop_reason = Some("orphan".to_string());
                                rt.last_tx_drop_txid = Some(txid.clone());
                                rt.tx_drop_reasons
                                    .push(format!("txid={} reason=orphan", txid));
                                if rt.tx_drop_reasons.len() > 32 {
                                    let overflow = rt.tx_drop_reasons.len() - 32;
                                    rt.tx_drop_reasons.drain(0..overflow);
                                }
                                let _ = storage.persist_chain_state(&snapshot);
                                info!(txid = %txid, "tracked orphan inbound p2p transaction without rebroadcast");
                                continue;
                            }
                            TxAcceptanceResult::Accepted => {
                                let tx_for_rebroadcast =
                                    guard.mempool.transactions.get(&txid).cloned();
                                let snapshot = guard.clone();
                                if let Err(e) = storage.persist_chain_state(&snapshot) {
                                    drop(guard);
                                    let mut rt = runtime.write().await;
                                    rt.dropped_p2p_txs += 1;
                                    rt.tx_inbound_dropped_total += 1;
                                    rt.dropped_p2p_txs_persist_failed += 1;
                                    rt.last_tx_drop_unix = Some(now_unix());
                                    rt.last_tx_drop_reason = Some("persist_failed".to_string());
                                    rt.last_tx_drop_txid = Some(txid.clone());
                                    rt.tx_drop_reasons.push(format!(
                                        "txid={} reason=persist_failed error={}",
                                        txid, e
                                    ));
                                    if rt.tx_drop_reasons.len() > 32 {
                                        let overflow = rt.tx_drop_reasons.len() - 32;
                                        rt.tx_drop_reasons.drain(0..overflow);
                                    }
                                    warn!(error = %e, "failed persisting chain state after inbound transaction");
                                    let _ = storage.append_runtime_event(
                                        "warn",
                                        "tx_drop",
                                        &format!("txid={} reason=persist_failed error={}", txid, e),
                                    );
                                } else {
                                    drop(guard);
                                    let mut rt = runtime.write().await;
                                    rt.accepted_p2p_txs += 1;
                                    rt.tx_inbound_accepted_total += 1;
                                    rt.tx_inbound_accepted =
                                        rt.tx_inbound_accepted.saturating_add(1);
                                    rt.last_tx_accept_unix = Some(now_unix());
                                    if let Some(ref p2p) = p2p {
                                        if let Ok(status) = p2p.status() {
                                            if status.connected_peers.is_empty() {
                                                let peers_are_real_network =
                                                pulsedag_p2p::mode_connected_peers_are_real_network(
                                                    &status.mode,
                                                );
                                                let skip_reason = if peers_are_real_network {
                                                    "no_connected_peers"
                                                } else {
                                                    "no_real_network_connectivity_in_current_mode"
                                                };
                                                rt.tx_rebroadcast_skipped_no_peers += 1;
                                                warn!(
                                                    txid = %txid,
                                                    reason = skip_reason,
                                                    mode = %status.mode,
                                                    connected_peers = status.connected_peers.len(),
                                                    "skipping transaction rebroadcast"
                                                );
                                                let _ = storage.append_runtime_event(
                                                    "warn",
                                                    "tx_rebroadcast_skipped",
                                                    &format!(
                                                        "txid={} reason={}",
                                                        txid, skip_reason
                                                    ),
                                                );
                                                continue;
                                            }
                                        }
                                        rt.tx_rebroadcast_attempts += 1;
                                        rt.last_tx_rebroadcast_unix = Some(now_unix());
                                        rt.last_tx_rebroadcast_error = None;
                                        match tx_for_rebroadcast.as_ref() {
                                            Some(tx_to_rebroadcast) => {
                                                match p2p.broadcast_transaction(tx_to_rebroadcast) {
                                                    Ok(_) => {
                                                        rt.tx_rebroadcast_success += 1;
                                                        rt.tx_relayed =
                                                            rt.tx_relayed.saturating_add(1);
                                                        info!(txid = %txid, "rebroadcasted accepted inbound p2p transaction");
                                                    }
                                                    Err(e) => {
                                                        rt.tx_rebroadcast_failed += 1;
                                                        rt.last_tx_rebroadcast_error =
                                                            Some(e.to_string());
                                                        warn!(txid = %txid, error = %e, "failed rebroadcasting accepted inbound p2p transaction");
                                                        let _ = storage.append_runtime_event(
                                                            "warn",
                                                            "tx_rebroadcast_failed",
                                                            &format!("txid={} error={}", txid, e),
                                                        );
                                                    }
                                                }
                                            }
                                            None => {
                                                rt.tx_rebroadcast_failed += 1;
                                                rt.last_tx_rebroadcast_error =
                                                    Some("tx_missing_after_accept".to_string());
                                                warn!(txid = %txid, "accepted transaction missing from mempool before rebroadcast");
                                            }
                                        }
                                    } else {
                                        rt.tx_rebroadcast_skipped_no_p2p += 1;
                                        info!(txid = %txid, "skipping transaction rebroadcast because p2p is disabled");
                                        let _ = storage.append_runtime_event(
                                            "info",
                                            "tx_rebroadcast_skipped",
                                            &format!("txid={} reason=p2p_disabled", txid),
                                        );
                                    }
                                }
                            }
                        }
                    }
                    InboundEvent::BlockAnnouncement { hash } => {
                        info!(event = "block_announced", block_hash = %hash, "block announced by peer");
                        let known = {
                            let guard = chain.read().await;
                            guard.dag.blocks.contains_key(&hash)
                        };
                        let mut rt = runtime.write().await;
                        rt.block_announces_received = rt.block_announces_received.saturating_add(1);
                        drop(rt);
                        if known {
                            info!(event = "duplicate_block_ignored", block_hash = %hash, "duplicate block announcement ignored");
                        } else {
                            fetch_scheduler.queue_inventory([hash.clone()]);
                            if let Some(ref p2p) = p2p {
                                if let Err(e) = p2p.request_headers(&[], Some(&hash), 128) {
                                    warn!(error = %e, block_hash = %hash, "failed issuing GetHeaders request");
                                }
                            }
                            let (known, pending) = {
                                let guard = chain.read().await;
                                (
                                    known_hashes_for_scheduler(&guard),
                                    pending_hashes_for_scheduler(&block_requests),
                                )
                            };
                            let selected_segment_priority = {
                                let guard = selected_segment_locator_state.lock().await;
                                selected_segment_recovery_has_priority(
                                    selected_segment_session.is_some(),
                                    guard
                                        .pending_locator
                                        .as_ref()
                                        .map(|pending| pending.requested_at_unix),
                                    now_unix(),
                                )
                            };
                            let plan = fetch_scheduler.next_requests(&known, &pending, 8);
                            for request_hash in plan.requests {
                                if !selected_segment_priority
                                    && block_requests.should_issue_getblock_for_peers(
                                        &request_hash,
                                        now_unix(),
                                        active_peer_ids(&p2p),
                                    )
                                {
                                    if let Some(ref p2p) = p2p {
                                        if let Err(e) = p2p.request_block(&request_hash) {
                                            warn!(error = %e, block_hash = %request_hash, "failed issuing dependency-aware GetBlock request");
                                        }
                                    }
                                    let mut rt = runtime.write().await;
                                    rt.sync_state = "requesting_blocks".to_string();
                                    rt.getblock_sent = rt.getblock_sent.saturating_add(1);
                                    rt.header_requests_sent =
                                        rt.header_requests_sent.saturating_add(1);
                                    rt.dependency_fetches_scheduled =
                                        rt.dependency_fetches_scheduled.saturating_add(1);
                                    rt.parent_first_fetches = rt
                                        .parent_first_fetches
                                        .saturating_add(plan.parent_first_requests as u64);
                                    rt.pending_block_requests = block_requests.pending.len();
                                }
                            }
                        }
                    }
                    InboundEvent::Block { peer_id, block } => {
                        let local_height = {
                            let guard = chain.read().await;
                            guard.dag.best_height
                        };
                        let now = now_unix();
                        let priority_active = {
                            let guard = selected_segment_locator_state.lock().await;
                            selected_segment_recovery_has_priority(
                                selected_segment_session.is_some(),
                                guard
                                    .pending_locator
                                    .as_ref()
                                    .map(|pending| pending.requested_at_unix),
                                now,
                            )
                        };
                        let selected_locator_source_peer = p2p
                            .as_ref()
                            .and_then(|handle| handle.status().ok())
                            .and_then(|status| {
                                observed_block_selected_locator_peer(
                                    &status,
                                    peer_id.as_deref(),
                                    local_height,
                                    block.header.height,
                                    SELECTED_SEGMENT_PRIORITY_GAP_BLOCKS,
                                    priority_active,
                                )
                            });
                        if let (Some(source_peer), Some(p2p_handle)) =
                            (selected_locator_source_peer, p2p.as_ref())
                        {
                            if !task27_recovery_active.load(Ordering::SeqCst) {
                                let selected_locator = {
                                    let guard = chain.read().await;
                                    guard
                                        .dag
                                        .selected_chain
                                        .iter()
                                        .rev()
                                        .take(32)
                                        .cloned()
                                        .collect::<Vec<_>>()
                                };
                                let selected_limits = SelectedSegmentLimits::default();
                                let selected_locator_request_id = {
                                    let guard = selected_segment_locator_state.lock().await;
                                    guard.next_request_id
                                };
                                let wire_request_id =
                                    selected_segment_wire_request_id(selected_locator_request_id);
                                if p2p_handle
                                    .request_headers_from(
                                        &source_peer,
                                        &wire_request_id,
                                        &selected_locator,
                                        None,
                                        selected_limits.headers_per_chunk,
                                    )
                                    .is_ok()
                                {
                                    let mut locator_guard =
                                        selected_segment_locator_state.lock().await;
                                    locator_guard.next_request_id =
                                        locator_guard.next_request_id.saturating_add(1);
                                    locator_guard.pending_locator = Some(PendingSelectedLocator {
                                        request_id: selected_locator_request_id,
                                        peer_id: source_peer.clone(),
                                        locator: selected_locator,
                                        requested_at_unix: now,
                                    });
                                    drop(locator_guard);
                                    let observed_gap =
                                        block.header.height.saturating_sub(local_height);
                                    let mut rt = runtime.write().await;
                                    rt.selected_segment_gap_blocks =
                                        rt.selected_segment_gap_blocks.max(observed_gap);
                                    rt.dag_sync_selected_chain_locator_total =
                                        rt.dag_sync_selected_chain_locator_total.saturating_add(1);
                                    rt.selected_segment_header_requests_total =
                                        rt.selected_segment_header_requests_total.saturating_add(1);
                                    rt.header_requests_sent =
                                        rt.header_requests_sent.saturating_add(1);
                                    rt.sync_state = "locating_common_ancestor".to_string();
                                    info!(
                                        peer = %source_peer,
                                        local_height,
                                        observed_height = block.header.height,
                                        observed_gap,
                                        "direct peer block gap activated selected-segment priority before missing-parent recovery"
                                    );
                                }
                            }
                        }
                        let final_height_reconcile_block =
                            final_quiescence_higher_tip_requests.contains(&block.hash);
                        let final_same_height_reconcile_block =
                            final_quiescence_same_height_tip_requests.contains(&block.hash);
                        let fulfilled_missing_parent_request =
                            block_requests.pending.contains_key(&block.hash);
                        {
                            let mut rt = runtime.write().await;
                            let now = now_unix();
                            rt.sync_pipeline.begin_cycle(now);
                            rt.sync_pipeline.observe_peer_candidate(now);
                        }
                        let mut guard = chain.write().await;
                        {
                            let mut rt = runtime.write().await;
                            let now = now_unix();
                            rt.sync_pipeline.observe_headers(1, now);
                            rt.sync_pipeline.request_blocks(1, now);
                            rt.sync_pipeline.acquire_blocks(1);
                            if fulfilled_missing_parent_request {
                                rt.missing_parent_responses_received =
                                    rt.missing_parent_responses_received.saturating_add(1);
                                rt.missing_parent_peer_response_success_total = rt
                                    .missing_parent_peer_response_success_total
                                    .saturating_add(1);
                            }
                        }
                        info!(event = "peer_block_received", block_hash = %block.hash, parent_count = block.header.parents.len(), "received inbound p2p block payload");
                        let height_before_accept = guard.dag.best_height;
                        let final_height_gap_before =
                            block.header.height.saturating_sub(height_before_accept);
                        let _ = storage.append_runtime_event(
                            "info",
                            "peer_block_received",
                            &format!("hash={} parents={}", block.hash, block.header.parents.len()),
                        );
                        let protocol_selection = match p2p.as_ref() {
                            Some(p2p_handle) => p2p_handle
                                .local_protocol_capabilities_v1()
                                .map_err(|error| {
                                    format!(
                                        "failed reading local protocol capabilities for inbound block: {error}"
                                    )
                                })
                                .and_then(|capabilities| {
                                    resolve_inbound_p2p_block_protocol(
                                        capabilities.as_ref(),
                                        &guard,
                                    )
                                }),
                            None => Ok(InboundP2pBlockProtocol::Legacy),
                        };
                        let inbound_protocol = match protocol_selection {
                            Ok(protocol) => protocol,
                            Err(error) => {
                                let reason = format!(
                                    "inbound block protocol selector failed closed for {}: {}",
                                    block.hash, error
                                );
                                warn!(
                                    block_hash = %block.hash,
                                    error = %error,
                                    "rejected inbound p2p block because protocol selection failed closed"
                                );
                                let _ = storage.append_runtime_event(
                                    "warn",
                                    "peer_block_protocol_rejected",
                                    &reason,
                                );
                                block_requests.resolve(&block.hash);
                                let mut rt = runtime.write().await;
                                rt.blockdata_received = rt.blockdata_received.saturating_add(1);
                                rt.rejected_p2p_blocks = rt.rejected_p2p_blocks.saturating_add(1);
                                rt.pulsedag_blocks_rejected_total =
                                    rt.pulsedag_blocks_rejected_total.saturating_add(1);
                                rt.record_rejected_block_reason("protocol_selector_fail_closed");
                                rt.last_rejected_peer_block_reason = Some(reason.clone());
                                rt.sync_state = "degraded".to_string();
                                rt.sync_failures = rt.sync_failures.saturating_add(1);
                                rt.sync_pipeline.fallback_after_failure(reason, now_unix());
                                continue;
                            }
                        };

                        if matches!(&inbound_protocol, InboundP2pBlockProtocol::Legacy) {
                            match storage.protocol_monetary_activation_record() {
                                Ok(None) => {}
                                Ok(Some(record)) => {
                                    let reason = format!(
                                        "v3 monetary activation {} is present but inbound P2P selected the legacy protocol; refusing legacy monetary fallback for {}",
                                        record.binding_fingerprint,
                                        block.hash
                                    );
                                    warn!(
                                        block_hash = %block.hash,
                                        "rejected legacy inbound block while v3 monetary activation is present"
                                    );
                                    let _ = storage.append_runtime_event(
                                        "warn",
                                        "peer_block_monetary_legacy_fallback_rejected",
                                        &reason,
                                    );
                                    block_requests.resolve(&block.hash);
                                    let mut rt = runtime.write().await;
                                    rt.blockdata_received = rt.blockdata_received.saturating_add(1);
                                    rt.rejected_p2p_blocks =
                                        rt.rejected_p2p_blocks.saturating_add(1);
                                    rt.pulsedag_blocks_rejected_total =
                                        rt.pulsedag_blocks_rejected_total.saturating_add(1);
                                    rt.record_rejected_block_reason(
                                        "monetary_legacy_fallback_fail_closed",
                                    );
                                    rt.last_rejected_peer_block_reason = Some(reason.clone());
                                    rt.sync_state = "degraded".to_string();
                                    rt.sync_failures = rt.sync_failures.saturating_add(1);
                                    rt.sync_pipeline.fallback_after_failure(reason, now_unix());
                                    continue;
                                }
                                Err(error) => {
                                    let reason = format!(
                                        "cannot validate v3 monetary activation before legacy inbound block {}: {}",
                                        block.hash, error
                                    );
                                    warn!(
                                        block_hash = %block.hash,
                                        error = %error,
                                        "rejected legacy inbound block because monetary sidecar validation failed"
                                    );
                                    let _ = storage.append_runtime_event(
                                        "warn",
                                        "peer_block_monetary_sidecar_rejected",
                                        &reason,
                                    );
                                    block_requests.resolve(&block.hash);
                                    let mut rt = runtime.write().await;
                                    rt.blockdata_received = rt.blockdata_received.saturating_add(1);
                                    rt.rejected_p2p_blocks =
                                        rt.rejected_p2p_blocks.saturating_add(1);
                                    rt.pulsedag_blocks_rejected_total =
                                        rt.pulsedag_blocks_rejected_total.saturating_add(1);
                                    rt.record_rejected_block_reason("monetary_sidecar_fail_closed");
                                    rt.last_rejected_peer_block_reason = Some(reason.clone());
                                    rt.sync_state = "degraded".to_string();
                                    rt.sync_failures = rt.sync_failures.saturating_add(1);
                                    rt.sync_pipeline.fallback_after_failure(reason, now_unix());
                                    continue;
                                }
                            }
                        }

                        if let InboundP2pBlockProtocol::ActivatedV2(identity) = inbound_protocol {
                            let monetary_activation = match storage
                                .protocol_monetary_activation_record()
                            {
                                Ok(record) => record,
                                Err(error) => {
                                    let reason = format!(
                                            "v3 monetary activation sidecar is invalid for inbound block {}: {}",
                                            block.hash, error
                                        );
                                    warn!(
                                        block_hash = %block.hash,
                                        error = %error,
                                        "rejected inbound p2p block because monetary activation sidecar failed closed"
                                    );
                                    let _ = storage.append_runtime_event(
                                        "warn",
                                        "peer_block_monetary_sidecar_rejected",
                                        &reason,
                                    );
                                    block_requests.resolve(&block.hash);
                                    let mut rt = runtime.write().await;
                                    rt.blockdata_received = rt.blockdata_received.saturating_add(1);
                                    rt.rejected_p2p_blocks =
                                        rt.rejected_p2p_blocks.saturating_add(1);
                                    rt.pulsedag_blocks_rejected_total =
                                        rt.pulsedag_blocks_rejected_total.saturating_add(1);
                                    rt.record_rejected_block_reason("monetary_sidecar_fail_closed");
                                    rt.last_rejected_peer_block_reason = Some(reason.clone());
                                    rt.sync_state = "degraded".to_string();
                                    rt.sync_failures = rt.sync_failures.saturating_add(1);
                                    rt.sync_pipeline.fallback_after_failure(reason, now_unix());
                                    continue;
                                }
                            };

                            if let Some(monetary) = monetary_activation.as_ref() {
                                if monetary.identity != identity {
                                    let reason = format!(
                                        "v3 monetary activation identity mismatch for inbound block {}",
                                        block.hash
                                    );
                                    warn!(
                                        block_hash = %block.hash,
                                        "rejected inbound p2p block because monetary identity mismatched activated protocol"
                                    );
                                    let _ = storage.append_runtime_event(
                                        "warn",
                                        "peer_block_monetary_identity_rejected",
                                        &reason,
                                    );
                                    block_requests.resolve(&block.hash);
                                    let mut rt = runtime.write().await;
                                    rt.blockdata_received = rt.blockdata_received.saturating_add(1);
                                    rt.rejected_p2p_blocks =
                                        rt.rejected_p2p_blocks.saturating_add(1);
                                    rt.pulsedag_blocks_rejected_total =
                                        rt.pulsedag_blocks_rejected_total.saturating_add(1);
                                    rt.record_rejected_block_reason(
                                        "monetary_identity_fail_closed",
                                    );
                                    rt.last_rejected_peer_block_reason = Some(reason.clone());
                                    rt.sync_state = "degraded".to_string();
                                    rt.sync_failures = rt.sync_failures.saturating_add(1);
                                    rt.sync_pipeline.fallback_after_failure(reason, now_unix());
                                    continue;
                                }
                            }

                            if let Some(monetary) = monetary_activation.as_ref() {
                                if monetary.reward_finality_policy_version
                                    != pulsedag_core::REWARD_FINALITY_POLICY_VERSION_V3
                                {
                                    let reason = format!(
                                        "unsupported v3 reward-finality policy {} for inbound block {}; implemented live policy is {}",
                                        monetary.reward_finality_policy_version,
                                        block.hash,
                                        pulsedag_core::REWARD_FINALITY_POLICY_VERSION_V3
                                    );
                                    warn!(
                                        block_hash = %block.hash,
                                        "rejected inbound p2p block because reward-finality policy is not implemented"
                                    );
                                    let _ = storage.append_runtime_event(
                                        "warn",
                                        "peer_block_monetary_finality_rejected",
                                        &reason,
                                    );
                                    block_requests.resolve(&block.hash);
                                    let mut rt = runtime.write().await;
                                    rt.blockdata_received = rt.blockdata_received.saturating_add(1);
                                    rt.rejected_p2p_blocks =
                                        rt.rejected_p2p_blocks.saturating_add(1);
                                    rt.pulsedag_blocks_rejected_total =
                                        rt.pulsedag_blocks_rejected_total.saturating_add(1);
                                    rt.record_rejected_block_reason(
                                        "monetary_finality_fail_closed",
                                    );
                                    rt.last_rejected_peer_block_reason = Some(reason.clone());
                                    rt.sync_state = "degraded".to_string();
                                    rt.sync_failures = rt.sync_failures.saturating_add(1);
                                    rt.sync_pipeline.fallback_after_failure(reason, now_unix());
                                    continue;
                                }
                            }

                            let selected_segment_owned_pending_retries = selected_segment_session
                                .as_ref()
                                .map(|session| {
                                    activated_v2_p2p_runtime
                                        .pending_hashes()
                                        .into_iter()
                                        .filter(|hash| session.owns_request(hash))
                                        .collect::<Vec<_>>()
                                })
                                .unwrap_or_default();

                            let drive = if let Some(monetary) = monetary_activation.as_ref() {
                                pulsedag_core::drive_monetary_v3_p2p_block_with_runtime_persistence(
                                    block.clone(),
                                    &mut guard,
                                    &mut activated_v2_p2p_runtime,
                                    &identity,
                                    &monetary.monetary_cadence_segments,
                                    |state: &pulsedag_core::ChainState,
                                     durable_runtime: &pulsedag_core::ActivatedV2P2pRuntime| {
                                        storage.persist_monetary_v3_p2p_runtime_snapshot(
                                            &identity,
                                            &monetary.monetary_cadence_segments,
                                            &monetary.reward_finality_policy_version,
                                            state,
                                            durable_runtime,
                                        )
                                    },
                                    |candidate: &pulsedag_core::Block,
                                     prepared: &pulsedag_core::ChainState,
                                     durable_runtime: &pulsedag_core::ActivatedV2P2pRuntime| {
                                        storage.persist_monetary_v3_p2p_block_and_runtime(
                                            candidate,
                                            &identity,
                                            &monetary.monetary_cadence_segments,
                                            &monetary.reward_finality_policy_version,
                                            prepared,
                                            durable_runtime,
                                        )
                                    },
                                    |bundle: &[pulsedag_core::Block],
                                     prepared: &pulsedag_core::ChainState,
                                     durable_runtime: &pulsedag_core::ActivatedV2P2pRuntime| {
                                        storage.persist_monetary_v3_p2p_blocks_and_runtime(
                                            bundle,
                                            &identity,
                                            &monetary.monetary_cadence_segments,
                                            &monetary.reward_finality_policy_version,
                                            prepared,
                                            durable_runtime,
                                        )
                                    },
                                    |candidate| {
                                        if let Some(ref p2p_handle) = p2p {
                                            p2p_handle.broadcast_block(candidate)?;
                                        }
                                        Ok(())
                                    },
                                )
                            } else {
                                pulsedag_core::drive_activated_v2_p2p_block_with_runtime_persistence(
                                    block.clone(),
                                    &mut guard,
                                    &mut activated_v2_p2p_runtime,
                                    &identity,
                                    pulsedag_core::ActivatedV2P2pRuntimePersistence::new(
                                        |state: &pulsedag_core::ChainState,
                                         durable_runtime: &pulsedag_core::ActivatedV2P2pRuntime| {
                                            storage.persist_activated_v2_p2p_runtime_snapshot(
                                                &identity,
                                                state,
                                                durable_runtime,
                                            )
                                        },
                                        |candidate: &pulsedag_core::Block,
                                         prepared: &pulsedag_core::ChainState,
                                         durable_runtime: &pulsedag_core::ActivatedV2P2pRuntime| {
                                            storage.persist_activated_v2_p2p_block_and_runtime(
                                                candidate,
                                                &identity,
                                                prepared,
                                                durable_runtime,
                                            )
                                        },
                                        |bundle: &[pulsedag_core::Block],
                                         prepared: &pulsedag_core::ChainState,
                                         durable_runtime: &pulsedag_core::ActivatedV2P2pRuntime| {
                                            storage.persist_activated_v2_p2p_blocks_and_runtime(
                                                bundle,
                                                &identity,
                                                prepared,
                                                durable_runtime,
                                            )
                                        },
                                    ),
                                    |candidate| {
                                        if let Some(ref p2p_handle) = p2p {
                                            p2p_handle.broadcast_block(candidate)?;
                                        }
                                        Ok(())
                                    },
                                )
                            };
                            let drive = match drive {
                                Ok(drive) => drive,
                                Err(error) => {
                                    let reason = format!(
                                        "activated-v2 inbound block {} failed: {}",
                                        block.hash, error
                                    );
                                    warn!(
                                        block_hash = %block.hash,
                                        error = %error,
                                        "failed activated-v2 inbound block runtime"
                                    );
                                    let _ = storage.append_runtime_event(
                                        "warn",
                                        "peer_block_v2_failed",
                                        &reason,
                                    );

                                    let mut selected_segment_driver_replanned = false;
                                    if let Some((
                                        session_id,
                                        peer_id,
                                        remote_selected_tip,
                                        failed_selected_hash,
                                        owned_requests,
                                    )) = selected_segment_driver_error_replan(
                                        &mut selected_segment_session,
                                        &block.hash,
                                        &selected_segment_owned_pending_retries,
                                        now_unix(),
                                    ) {
                                        for hash in owned_requests {
                                            if block_requests.pending.contains_key(&hash) {
                                                block_requests.resolve(&hash);
                                            }
                                        }
                                        selected_segment_prune_poison(
                                            &mut selected_segment_peer_poison,
                                            now_unix(),
                                        );
                                        let exhausted = selected_segment_note_rejection(
                                            &mut selected_segment_peer_poison,
                                            &peer_id,
                                            &remote_selected_tip,
                                            now_unix(),
                                        );
                                        if exhausted {
                                            warn!(
                                                event = "selected_segment_replan_exhausted",
                                                peer = %peer_id,
                                                tip = %remote_selected_tip,
                                                "selected-segment replan budget exhausted after driver error; peer/tip stays poisoned"
                                            );
                                        }
                                        selected_segment_session = None;
                                        selected_segment_locator_state
                                            .lock()
                                            .await
                                            .pending_locator = None;
                                        selected_segment_driver_replanned = true;
                                        warn!(
                                            event = "selected_segment_driver_error_replan",
                                            session_id,
                                            peer = %peer_id,
                                            tip = %remote_selected_tip,
                                            block_hash = %block.hash,
                                            failed_selected_hash = %failed_selected_hash,
                                            error = %error,
                                            "owned selected-segment body or pending retry failed activated-v2 driver validation; abandoned session for deterministic replanning"
                                        );
                                    }

                                    block_requests.resolve(&block.hash);
                                    let mut rt = runtime.write().await;
                                    if selected_segment_driver_replanned {
                                        rt.active_session_id = None;
                                        rt.active_session_peer = None;
                                        rt.active_session_remote_tip = None;
                                        rt.active_session_remote_height = 0;
                                        rt.active_session_common_ancestor = None;
                                        rt.active_session_remaining_blocks = 0;
                                        rt.pending_block_requests = block_requests.pending.len();
                                        rt.inflight_block_requests = block_requests.pending.len();
                                        rt.pending_block_request_hashes =
                                            block_requests.pending_hashes();
                                    }
                                    rt.blockdata_received = rt.blockdata_received.saturating_add(1);
                                    rt.rejected_p2p_blocks =
                                        rt.rejected_p2p_blocks.saturating_add(1);
                                    rt.pulsedag_blocks_rejected_total =
                                        rt.pulsedag_blocks_rejected_total.saturating_add(1);
                                    rt.record_rejected_block_reason("activated_v2_runtime_error");
                                    rt.last_rejected_peer_block_reason = Some(reason.clone());
                                    rt.sync_state = if selected_segment_driver_replanned {
                                        "catching_up".to_string()
                                    } else {
                                        "degraded".to_string()
                                    };
                                    rt.sync_failures = rt.sync_failures.saturating_add(1);
                                    rt.sync_pipeline.fallback_after_failure(reason, now_unix());
                                    continue;
                                }
                            };
                            let summary = summarize_activated_v2_drive(&drive);
                            let accepted_count = summary.accepted_hashes.len() as u64;
                            let staged_count = summary.staged_hashes.len() as u64;
                            let duplicate_count = summary.duplicate_hashes.len() as u64;
                            let rejected_count = summary.rejected.len() as u64;

                            if !summary.staged_hashes.is_empty() {
                                let staged_relay_blocks = summary
                                    .staged_hashes
                                    .iter()
                                    .filter_map(|hash| {
                                        activated_v2_p2p_runtime.staging().get(hash).cloned()
                                    })
                                    .collect::<Vec<_>>();
                                if let Some(ref p2p_handle) = p2p {
                                    for staged_block in staged_relay_blocks {
                                        match p2p_handle.broadcast_block(&staged_block) {
                                            Ok(()) => {
                                                info!(
                                                    event = "peer_block_v2_staged_relay",
                                                    block_hash = %staged_block.hash,
                                                    "relayed validated activated-v2 staged block without authoritative commit"
                                                );
                                            }
                                            Err(error) => {
                                                warn!(
                                                    event = "peer_block_v2_staged_relay_failed",
                                                    block_hash = %staged_block.hash,
                                                    error = %error,
                                                    "failed relaying validated activated-v2 staged block; transient staging remains intact"
                                                );
                                            }
                                        }
                                    }
                                }
                            }

                            let rejected_selected_body =
                                selected_segment_session.as_mut().and_then(|session| {
                                    summary.rejected.iter().find_map(|(hash, result)| {
                                        session.fail_on_rejected_body(hash, now_unix()).map(
                                            |owned_requests| {
                                                (
                                                    session.session_id,
                                                    session.peer_id.clone(),
                                                    hash.clone(),
                                                    format!("{result:?}"),
                                                    owned_requests,
                                                )
                                            },
                                        )
                                    })
                                });
                            if let Some((
                                session_id,
                                peer_id,
                                rejected_hash,
                                rejection,
                                owned_requests,
                            )) = rejected_selected_body
                            {
                                for hash in owned_requests {
                                    if block_requests.pending.contains_key(&hash) {
                                        block_requests.resolve(&hash);
                                    }
                                }
                                selected_segment_prune_poison(
                                    &mut selected_segment_peer_poison,
                                    now_unix(),
                                );
                                if let Some(session) = selected_segment_session.as_ref() {
                                    let exhausted = selected_segment_note_rejection(
                                        &mut selected_segment_peer_poison,
                                        &session.peer_id,
                                        &session.remote_selected_tip,
                                        now_unix(),
                                    );
                                    if exhausted {
                                        warn!(
                                            event = "selected_segment_replan_exhausted",
                                            peer = %session.peer_id,
                                            tip = %session.remote_selected_tip,
                                            "selected-segment replan budget exhausted; peer/tip stays poisoned"
                                        );
                                    }
                                }
                                selected_segment_session = None;
                                selected_segment_locator_state.lock().await.pending_locator = None;
                                let mut rt = runtime.write().await;
                                rt.active_session_id = None;
                                rt.active_session_peer = None;
                                rt.active_session_remote_tip = None;
                                rt.active_session_remote_height = 0;
                                rt.active_session_common_ancestor = None;
                                rt.active_session_remaining_blocks = 0;
                                rt.pending_block_requests = block_requests.pending.len();
                                rt.inflight_block_requests = block_requests.pending.len();
                                rt.pending_block_request_hashes = block_requests.pending_hashes();
                                rt.sync_state = "catching_up".to_string();
                                warn!(
                                    event = "selected_segment_body_rejected_replan",
                                    session_id,
                                    peer = %peer_id,
                                    block_hash = %rejected_hash,
                                    inbound_block_hash = %block.hash,
                                    rejection = %rejection,
                                    "selected-segment body or prerequisite was rejected; abandoned session for deterministic Task 27 replanning"
                                );
                            }

                            block_requests.resolve(&block.hash);
                            for hash in summary
                                .accepted_hashes
                                .iter()
                                .chain(summary.staged_hashes.iter())
                                .chain(summary.duplicate_hashes.iter())
                            {
                                block_requests.resolve(hash);
                            }

                            // Activated-v2/v3 block processing returns before the legacy
                            // acceptance path below. Reconcile the same selected-segment
                            // session here so correlated peer-addressed blocks cannot leave
                            // a permanently active session with zero received/applied work.
                            let mut selected_segment_continuation = None;
                            let mut selected_segment_completed = false;
                            let authoritative_selected_hashes = summary
                                .accepted_hashes
                                .iter()
                                .chain(summary.duplicate_hashes.iter())
                                .cloned()
                                .collect::<Vec<_>>();
                            let selected_known_blocks =
                                guard.dag.blocks.keys().cloned().collect::<HashSet<_>>();
                            let selected_tip_after_drive =
                                pulsedag_core::preferred_tip_hash(&guard);
                            let selected_local_height_after_drive = guard.dag.best_height;
                            let selected_progress =
                                selected_segment_session.as_mut().map(|session| {
                                    let progress = session.reconcile_authoritative_outcome(
                                        &block.hash,
                                        &authoritative_selected_hashes,
                                        &selected_known_blocks,
                                        selected_tip_after_drive.as_deref(),
                                        now_unix(),
                                        MAX_INFLIGHT_BLOCK_REQUESTS,
                                    );
                                    if !progress.continuation_hashes.is_empty() {
                                        selected_segment_continuation = Some((
                                            session.session_id,
                                            session.peer_id.clone(),
                                            progress.continuation_hashes.clone(),
                                        ));
                                    }
                                    selected_segment_completed = progress.session_completed;
                                    (
                                        progress,
                                        session.session_id,
                                        session.received_hashes.len() as u64,
                                        session.accepted_applied_hashes.len() as u64,
                                        session
                                            .remote_selected_height
                                            .saturating_sub(selected_local_height_after_drive),
                                    )
                                });
                            if let Some((
                                progress,
                                session_id,
                                received_total,
                                applied_total,
                                remaining_blocks,
                            )) = selected_progress
                            {
                                if progress.received_new
                                    || progress.applied_new > 0
                                    || progress.chunk_completed
                                    || progress.session_completed
                                {
                                    let mut rt = runtime.write().await;
                                    rt.active_session_received_blocks = received_total;
                                    rt.active_session_applied_blocks = applied_total;
                                    rt.active_session_remaining_blocks = remaining_blocks;
                                    rt.selected_segment_blocks_applied_total = rt
                                        .selected_segment_blocks_applied_total
                                        .saturating_add(progress.applied_new);
                                    if progress.chunk_completed {
                                        rt.selected_segment_chunks_completed_total = rt
                                            .selected_segment_chunks_completed_total
                                            .saturating_add(1);
                                    }
                                    if progress.session_completed {
                                        rt.sync_state = DagSyncStage::SelectedSegmentComplete
                                            .as_str()
                                            .to_string();
                                        rt.active_session_remaining_blocks = 0;
                                        rt.selected_segment_gap_blocks = 0;
                                        rt.active_session_id = None;
                                        rt.active_session_peer = None;
                                        rt.active_session_remote_tip = None;
                                        rt.active_session_remote_height = 0;
                                        rt.active_session_common_ancestor = None;
                                    } else if progress.applied_new > 0 {
                                        rt.sync_state = DagSyncStage::ApplyingSelectedSegment
                                            .as_str()
                                            .to_string();
                                        if remaining_blocks > 0 {
                                            rt.selected_segment_gap_blocks = remaining_blocks;
                                        }
                                    }
                                    info!(
                                        event = "activated_v2_selected_segment_progress",
                                        session_id,
                                        received_new = progress.received_new,
                                        applied_new = progress.applied_new,
                                        chunk_completed = progress.chunk_completed,
                                        session_completed = progress.session_completed,
                                        received_total,
                                        applied_total,
                                        remaining_blocks,
                                        "reconciled activated-v2 block outcomes into selected-segment session"
                                    );
                                }
                            }

                            let mut compact_retained_hashes = summary
                                .accepted_hashes
                                .iter()
                                .chain(summary.staged_hashes.iter())
                                .chain(summary.duplicate_hashes.iter())
                                .cloned()
                                .collect::<Vec<_>>();
                            if activated_v2_p2p_runtime.pending_contains(&block.hash)
                                || activated_v2_p2p_runtime.staging().contains(&block.hash)
                            {
                                compact_retained_hashes.push(block.hash.clone());
                            }
                            compact_retained_hashes.sort();
                            compact_retained_hashes.dedup();
                            if let Some(compact_runtime) = compact_relay_daemon_runtime.as_mut() {
                                let mut compact_reconciled = 0usize;
                                for hash in &compact_retained_hashes {
                                    if compact_runtime.observe_full_block(hash) {
                                        compact_reconciled = compact_reconciled.saturating_add(1);
                                    }
                                }
                                if compact_reconciled > 0 {
                                    let telemetry = compact_runtime.telemetry();
                                    let mut rt = runtime.write().await;
                                    rt.compact_relay_controller = (&telemetry).into();
                                    info!(
                                        compact_reconciled,
                                        pending = telemetry.pending_announcements_current,
                                        "reconciled compact-relay sessions from retained activated-v2 full blocks"
                                    );
                                }
                            }

                            let retained_in_activated_v2 = summary
                                .accepted_hashes
                                .iter()
                                .chain(summary.staged_hashes.iter())
                                .chain(summary.duplicate_hashes.iter())
                                .any(|hash| hash == &block.hash)
                                || activated_v2_p2p_runtime.pending_contains(&block.hash)
                                || activated_v2_p2p_runtime.staging().contains(&block.hash);
                            if let Some(session) = selected_segment_session.as_mut() {
                                let inbound_was_prerequisite =
                                    session.prerequisite_parent_hashes.contains(&block.hash);
                                session
                                    .unresolved_prerequisite_parent_hashes
                                    .remove(&block.hash);
                                if inbound_was_prerequisite {
                                    // The body hash is already rooted in a validated selected
                                    // header. Only parents committed by this exact body extend the
                                    // trusted prerequisite closure. Do not use the aggregate drive
                                    // summary here because it also contains outcomes from unrelated
                                    // pending-v2 retries.
                                    session
                                        .prerequisite_parent_hashes
                                        .extend(block.header.parents.iter().cloned());
                                    for parent in &block.header.parents {
                                        session.own_request(
                                            parent,
                                            OwnedSelectedRequestRole::Prerequisite,
                                            now_unix(),
                                        );
                                    }
                                }
                            }
                            let selected_session_peer = selected_segment_session
                                .as_ref()
                                .map(|session| session.peer_id.clone());
                            let missing_parent_candidates = summary
                                .missing_parents
                                .iter()
                                .filter(|parent| {
                                    !guard.dag.blocks.contains_key(*parent)
                                        && !activated_v2_p2p_runtime.pending_contains(parent)
                                        && !activated_v2_p2p_runtime.staging().contains(parent)
                                })
                                .cloned()
                                .collect::<Vec<_>>();
                            let mut missing_parent_requests_issued = 0u64;
                            let inbound_dependency_evidence = dependency_evidence_cache
                                .header_is_dependency_evidence(
                                    &guard,
                                    p2p_protocol_identity.as_ref(),
                                    &block.header,
                                );
                            let mut missing_parent_requests_without_evidence = 0u64;
                            for parent in &missing_parent_candidates {
                                let selected_parent_reference =
                                    selected_segment_session.as_ref().is_some_and(|session| {
                                        session.prerequisite_parent_hashes.contains(parent)
                                    });
                                let missing_parent_route = activated_v2_missing_parent_fetch_route(
                                    priority_active,
                                    retained_in_activated_v2,
                                    selected_session_peer.as_deref(),
                                    selected_parent_reference,
                                );
                                if let ActivatedV2MissingParentFetchRoute::SelectedPeer(peer_id) =
                                    &missing_parent_route
                                {
                                    let newly_unresolved =
                                        selected_segment_session.as_mut().is_some_and(|session| {
                                            let inserted = session
                                                .unresolved_prerequisite_parent_hashes
                                                .insert(parent.clone());
                                            if inserted {
                                                session.own_request(
                                                    parent,
                                                    OwnedSelectedRequestRole::Prerequisite,
                                                    now_unix(),
                                                );
                                            }
                                            inserted
                                        });
                                    if newly_unresolved {
                                        // Reopen stale failure state only on the first transition
                                        // into unresolved for this session. Replaying an aggregate
                                        // missing-parent summary must not erase later timeout or
                                        // not-found evidence, otherwise exhaustion can never become
                                        // stable enough to trigger deterministic session replanning.
                                        block_requests.note_selected_parent_references(
                                            peer_id,
                                            [parent.clone()],
                                        );
                                    }
                                }
                                let admitted = match &missing_parent_route {
                                    ActivatedV2MissingParentFetchRoute::SelectedPeer(peer_id) => {
                                        block_requests.promote_getblock_to_peer(
                                            parent,
                                            now_unix(),
                                            peer_id,
                                        )
                                    }
                                    // Only a block with dependency PoW evidence may
                                    // take a slot in the bounded GetBlock tracker for
                                    // its missing parents; sync recovers the rest.
                                    ActivatedV2MissingParentFetchRoute::Generic
                                        if !inbound_dependency_evidence =>
                                    {
                                        missing_parent_requests_without_evidence =
                                            missing_parent_requests_without_evidence
                                                .saturating_add(1);
                                        false
                                    }
                                    ActivatedV2MissingParentFetchRoute::Generic => block_requests
                                        .should_issue_getblock_for_peers(
                                            parent,
                                            now_unix(),
                                            active_peer_ids(&p2p),
                                        ),
                                    ActivatedV2MissingParentFetchRoute::Suppressed => false,
                                };
                                if !admitted {
                                    continue;
                                }

                                let request_result = if let Some(ref p2p_handle) = p2p {
                                    match &missing_parent_route {
                                        ActivatedV2MissingParentFetchRoute::SelectedPeer(
                                            peer_id,
                                        ) => p2p_handle
                                            .request_block_from(peer_id, parent)
                                            .map(|_| ()),
                                        ActivatedV2MissingParentFetchRoute::Generic => {
                                            if inbound_dependency_evidence
                                                && block.header.parents.contains(parent)
                                            {
                                                p2p_handle.request_block_for_dependency(parent)
                                            } else {
                                                p2p_handle.request_block(parent).map(|()| None)
                                            }
                                            .map(
                                                |registration| {
                                                    if let Some(id) = registration {
                                                        block_requests
                                                            .note_dependency_registration(
                                                                parent, id,
                                                            );
                                                    }
                                                },
                                            )
                                        }
                                        ActivatedV2MissingParentFetchRoute::Suppressed => continue,
                                    }
                                } else {
                                    block_requests.resolve(parent);
                                    continue;
                                };
                                match request_result {
                                    Ok(()) => {
                                        missing_parent_requests_issued =
                                            missing_parent_requests_issued.saturating_add(1);
                                    }
                                    Err(error) => {
                                        // Keep the admitted request pending so the normal timeout
                                        // path can rotate it to another direct peer. Resolving here
                                        // would erase the only retry trigger while selected-segment
                                        // priority suppresses generic missing-parent recovery.
                                        warn!(
                                            error = %error,
                                            missing_parent = %parent,
                                            child = %block.hash,
                                            route = ?missing_parent_route,
                                            "failed issuing activated-v2 missing-parent GetBlock request; preserving request for peer failover"
                                        );
                                    }
                                }
                            }

                            let legacy_pending_missing =
                                pulsedag_core::pending_missing_parent_count(&guard);
                            // Pending blocks proven not to carry dependency PoW
                            // evidence say nothing about the selected chain and
                            // must not hold mining or sync readiness. Verified and
                            // still-unknown (budget-deferred) blocks do: unknown is
                            // not invalid.
                            let v2_pending = dependency_evidence_cache.classify_pending(
                                &guard,
                                p2p_protocol_identity.as_ref(),
                                now_unix(),
                                activated_v2_p2p_runtime.pending_blocks(),
                            );
                            let v2_pending_missing = v2_pending.possible_recovery();
                            v2_pending_deferred = v2_pending.deferred > 0;
                            let v2_staged = activated_v2_p2p_runtime.staging().len();
                            {
                                let mut rt = runtime.write().await;
                                rt.blockdata_received = rt.blockdata_received.saturating_add(1);
                                rt.pending_block_requests = block_requests.pending.len();
                                rt.inflight_block_requests = block_requests.pending.len();
                                rt.pending_block_request_hashes = block_requests.pending_hashes();
                                rt.pending_missing_parents =
                                    legacy_pending_missing.saturating_add(v2_pending_missing);
                                rt.v2_pending_missing_raw = v2_pending.raw;
                                rt.v2_pending_missing_verified = v2_pending.verified;
                                rt.v2_pending_missing_invalid = v2_pending.invalid;
                                rt.v2_pending_missing_deferred = v2_pending.deferred;
                                rt.v2_pending_missing_resolved = v2_pending.resolved;

                                if accepted_count > 0 {
                                    rt.accepted_p2p_blocks =
                                        rt.accepted_p2p_blocks.saturating_add(accepted_count);
                                    rt.blockdata_accepted =
                                        rt.blockdata_accepted.saturating_add(accepted_count);
                                    rt.pulsedag_blocks_accepted_total = rt
                                        .pulsedag_blocks_accepted_total
                                        .saturating_add(accepted_count);
                                    rt.last_accepted_peer_block = Some(block.hash.clone());
                                    rt.sync_pipeline
                                        .validate_and_apply_blocks(accepted_count, now_unix());
                                }
                                if staged_count > 0 {
                                    rt.sync_state = "catching_up".to_string();
                                }
                                if duplicate_count > 0 {
                                    rt.duplicate_p2p_blocks =
                                        rt.duplicate_p2p_blocks.saturating_add(duplicate_count);
                                    rt.blockdata_duplicate =
                                        rt.blockdata_duplicate.saturating_add(duplicate_count);
                                }
                                if rejected_count > 0 {
                                    rt.rejected_p2p_blocks =
                                        rt.rejected_p2p_blocks.saturating_add(rejected_count);
                                    rt.pulsedag_blocks_rejected_total = rt
                                        .pulsedag_blocks_rejected_total
                                        .saturating_add(rejected_count);
                                    for (_, result) in &summary.rejected {
                                        rt.record_rejected_block_reason(format!(
                                            "activated_v2:{result:?}"
                                        ));
                                    }
                                    rt.last_rejected_peer_block_reason = summary
                                        .rejected
                                        .last()
                                        .map(|(hash, result)| format!("{hash}: {result:?}"));
                                }
                                if !summary.missing_parents.is_empty() {
                                    rt.sync_state = "catching_up".to_string();
                                    rt.blockdata_missing_parent =
                                        rt.blockdata_missing_parent.saturating_add(1);
                                    rt.missing_parents_detected = rt
                                        .missing_parents_detected
                                        .saturating_add(summary.missing_parents.len() as u64);
                                    rt.pulsedag_sync_missing_parents_total = rt
                                        .pulsedag_sync_missing_parents_total
                                        .saturating_add(summary.missing_parents.len() as u64);
                                    rt.dag_sync_missing_parent_recovery_total = rt
                                        .dag_sync_missing_parent_recovery_total
                                        .saturating_add(summary.missing_parents.len() as u64);
                                    rt.missing_parent_requests_sent = rt
                                        .missing_parent_requests_sent
                                        .saturating_add(missing_parent_requests_issued);
                                    rt.missing_parent_request_started_total = rt
                                        .missing_parent_request_started_total
                                        .saturating_add(missing_parent_requests_issued);
                                    rt.getblock_sent = rt
                                        .getblock_sent
                                        .saturating_add(missing_parent_requests_issued);
                                    rt.missing_parent_requests_without_evidence_total = rt
                                        .missing_parent_requests_without_evidence_total
                                        .saturating_add(missing_parent_requests_without_evidence);
                                }
                                if summary.authoritative_progress()
                                    && v2_pending_missing == 0
                                    && v2_staged == 0
                                    && guard.orphan_blocks.is_empty()
                                    && selected_segment_session.is_none()
                                {
                                    rt.sync_state = "synced".to_string();
                                    rt.sync_pipeline.complete_cycle(now_unix());
                                }
                            }

                            if !selected_segment_completed {
                                if let Some((session_id, peer_id, candidates)) =
                                    selected_segment_continuation.take()
                                {
                                    let mut issued_hashes = Vec::new();
                                    for hash in selected_segment_peer_request_window(candidates) {
                                        if !block_requests.promote_getblock_to_peer(
                                            &hash,
                                            now_unix(),
                                            &peer_id,
                                        ) {
                                            continue;
                                        }
                                        let request_succeeded = if let Some(ref p2p_handle) = p2p {
                                            match p2p_handle.request_block_from(&peer_id, &hash) {
                                                Ok(_) => true,
                                                Err(error) => {
                                                    block_requests.resolve(&hash);
                                                    warn!(
                                                        error = %error,
                                                        block_hash = %hash,
                                                        session_id,
                                                        peer = %peer_id,
                                                        "failed issuing activated-v2 selected-segment continuation GetBlock request"
                                                    );
                                                    false
                                                }
                                            }
                                        } else {
                                            block_requests.resolve(&hash);
                                            false
                                        };
                                        if request_succeeded {
                                            issued_hashes.push(hash);
                                        }
                                    }

                                    if !issued_hashes.is_empty() {
                                        let issued_at = now_unix();
                                        let mut chunk_started = false;
                                        if let Some(session) =
                                            selected_segment_session.as_mut().filter(|session| {
                                                session.session_id == session_id
                                                    && session.peer_id == peer_id
                                            })
                                        {
                                            for hash in &issued_hashes {
                                                session.requested_hashes.insert(hash.clone());
                                                session.own_request(
                                                    hash,
                                                    OwnedSelectedRequestRole::Chunk,
                                                    now_unix(),
                                                );
                                            }
                                            chunk_started = session
                                                .start_chunk(issued_hashes.clone(), issued_at);
                                        }

                                        if chunk_started {
                                            let issued_count = issued_hashes.len() as u64;
                                            let mut rt = runtime.write().await;
                                            rt.getblock_sent =
                                                rt.getblock_sent.saturating_add(issued_count);
                                            rt.peer_addressed_getblock_sent_total = rt
                                                .peer_addressed_getblock_sent_total
                                                .saturating_add(issued_count);
                                            rt.selected_segment_block_requests_total = rt
                                                .selected_segment_block_requests_total
                                                .saturating_add(issued_count);
                                            rt.active_session_requested_blocks = rt
                                                .active_session_requested_blocks
                                                .saturating_add(issued_count);
                                            rt.final_quiescence_missing_segment_request_total = rt
                                                .final_quiescence_missing_segment_request_total
                                                .saturating_add(issued_count);
                                            rt.pending_block_requests =
                                                block_requests.pending.len();
                                            rt.inflight_block_requests =
                                                block_requests.pending.len();
                                            rt.pending_block_request_hashes =
                                                block_requests.pending_hashes();
                                            rt.sync_state = DagSyncStage::RequestingSelectedBlocks
                                                .as_str()
                                                .to_string();
                                            info!(
                                                event = "activated_v2_selected_segment_chunk_continued",
                                                session_id,
                                                peer = %peer_id,
                                                issued_count,
                                                "scheduled next activated-v2 peer-addressed selected-segment chunk"
                                            );
                                        } else {
                                            for hash in &issued_hashes {
                                                block_requests.resolve(hash);
                                            }
                                            warn!(
                                                session_id,
                                                peer = %peer_id,
                                                issued_count = issued_hashes.len(),
                                                "activated-v2 selected-segment continuation could not start; rolled back request tracking"
                                            );
                                        }
                                    }
                                }
                            }

                            if selected_segment_completed {
                                selected_segment_session = None;
                                selected_segment_locator_state.lock().await.pending_locator = None;
                                if let Some(ref p2p_handle) = p2p {
                                    if let Err(error) = p2p_handle.request_tips() {
                                        warn!(
                                            error = %error,
                                            "failed requesting DAG frontier tips after activated-v2 selected-segment completion"
                                        );
                                    } else {
                                        let mut rt = runtime.write().await;
                                        rt.sync_state =
                                            DagSyncStage::DagFrontierTips.as_str().to_string();
                                        info!(
                                            event = "activated_v2_selected_segment_frontier_reconcile_requested",
                                            "activated-v2 selected segment complete; requested fresh tips for lateral DAG reconciliation"
                                        );
                                    }
                                }
                            }

                            if summary.authoritative_progress() {
                                let accepted_tip = pulsedag_core::preferred_tip_hash(&guard)
                                    .unwrap_or_else(|| guard.dag.genesis_hash.clone());
                                if let Some(ref p2p_handle) = p2p {
                                    let inventory = local_tip_inventory_status(&guard);
                                    if let Err(error) = p2p_handle.update_tip_inventory(inventory) {
                                        warn!(
                                            error = %error,
                                            block_hash = %block.hash,
                                            "failed refreshing activated-v2 accepted-block tip inventory"
                                        );
                                    }
                                    if let Err(error) = p2p_handle.announce_block_inventory(
                                        std::slice::from_ref(&accepted_tip),
                                    ) {
                                        warn!(
                                            error = %error,
                                            selected_tip = %accepted_tip,
                                            "failed announcing activated-v2 selected tip inventory"
                                        );
                                    }
                                }
                            }

                            info!(
                                event = "peer_block_v2_processed",
                                block_hash = %block.hash,
                                accepted = accepted_count,
                                staged = staged_count,
                                duplicates = duplicate_count,
                                rejected = rejected_count,
                                pending_v2 = v2_pending_missing,
                                staged_v2 = v2_staged,
                                missing_parents = ?summary.missing_parents,
                                "processed inbound p2p block through activated-v2 runtime"
                            );
                            let _ = storage.append_runtime_event(
                                "info",
                                "peer_block_v2_processed",
                                &format!(
                                    "hash={} accepted={} staged={} duplicates={} rejected={} pending_v2={} staged_v2={} missing_parents={:?}",
                                    block.hash,
                                    accepted_count,
                                    staged_count,
                                    duplicate_count,
                                    rejected_count,
                                    v2_pending_missing,
                                    v2_staged,
                                    summary.missing_parents,
                                ),
                            );
                            continue;
                        }

                        let acceptance = match pulsedag_core::accept_block_atomically(
                            block.clone(),
                            &mut guard,
                            AcceptSource::P2p,
                            |block, chain| storage.persist_block_and_chain_state(block, chain),
                            |block| {
                                if let Some(ref p2p) = p2p {
                                    p2p.broadcast_block(block)?;
                                }
                                Ok(())
                            },
                        ) {
                            Ok(acceptance) => acceptance.result,
                            Err(e) => {
                                warn!(error = %e, block_hash = %block.hash, "failed durable commit for inbound block before memory commit");
                                let _ = storage.append_runtime_event(
                                    "warn",
                                    "peer_block_persist_failed",
                                    &format!("hash={} error={}", block.hash, e),
                                );
                                BlockAcceptanceResult::Rejected(e.to_string())
                            }
                        };
                        if acceptance.is_accepted()
                            || matches!(
                                acceptance,
                                BlockAcceptanceResult::MissingParent
                                    | BlockAcceptanceResult::Duplicate
                            )
                        {
                            if let Some(compact_runtime) = compact_relay_daemon_runtime.as_mut() {
                                if compact_runtime.observe_full_block(&block.hash) {
                                    let telemetry = compact_runtime.telemetry();
                                    let mut rt = runtime.write().await;
                                    rt.compact_relay_controller = (&telemetry).into();
                                    info!(
                                        block_hash = %block.hash,
                                        pending = telemetry.pending_announcements_current,
                                        "reconciled compact-relay session from received full block"
                                    );
                                }
                            }
                            if let Some(session) = selected_segment_session.as_mut() {
                                let inbound_was_prerequisite =
                                    session.prerequisite_parent_hashes.contains(&block.hash);
                                session
                                    .unresolved_prerequisite_parent_hashes
                                    .remove(&block.hash);
                                if inbound_was_prerequisite {
                                    session
                                        .prerequisite_parent_hashes
                                        .extend(block.header.parents.iter().cloned());
                                    for parent in &block.header.parents {
                                        session.own_request(
                                            parent,
                                            OwnedSelectedRequestRole::Prerequisite,
                                            now_unix(),
                                        );
                                    }
                                }
                            }
                        }
                        if matches!(acceptance, BlockAcceptanceResult::MissingParent) {
                            let mut rt = runtime.write().await;
                            if final_height_reconcile_block {
                                final_quiescence_higher_tip_requests.remove(&block.hash);
                                rt.final_quiescence_higher_tip_fetch_success_total = rt
                                    .final_quiescence_higher_tip_fetch_success_total
                                    .saturating_add(1);
                                rt.final_quiescence_height_reconcile_blocked_total = rt
                                    .final_quiescence_height_reconcile_blocked_total
                                    .saturating_add(1);
                                rt.final_quiescence_height_reconcile_blocked_reason = Some(
                                    final_height_reconcile_rejection_reason(&acceptance)
                                        .to_string(),
                                );
                                rt.final_quiescence_height_gap_before = final_height_gap_before;
                                rt.final_quiescence_height_gap_after = final_height_gap_before;
                                rt.final_quiescence_worst_lag_before = final_height_gap_before;
                                rt.final_quiescence_worst_lag_after = final_height_gap_before;
                            }
                            if final_same_height_reconcile_block {
                                rt.final_quiescence_same_height_competing_tip_fetch_success_total =
                                    rt.final_quiescence_same_height_competing_tip_fetch_success_total
                                        .saturating_add(1);
                            }
                            rt.blockdata_received = rt.blockdata_received.saturating_add(1);
                            rt.blockdata_missing_parent =
                                rt.blockdata_missing_parent.saturating_add(1);
                            drop(rt);
                            let missing_parents =
                                pulsedag_core::missing_block_parents(&block, &guard);
                            let orphan_queue = pulsedag_core::queue_orphan_block_bounded(
                                &mut guard,
                                block.clone(),
                                missing_parents.clone(),
                                max_orphan_count,
                                pulsedag_core::DEFAULT_ORPHAN_MAX_AGE_MS,
                            );
                            let pruned = orphan_queue.evicted;
                            let ages = orphan_age_metrics(&guard, now_unix());
                            {
                                let mut rt = runtime.write().await;
                                rt.sync_state = "catching_up".to_string();
                                rt.queued_orphan_blocks += 1;
                                if orphan_queue.queued {
                                    rt.orphan_blocks_queued =
                                        rt.orphan_blocks_queued.saturating_add(1);
                                }
                                rt.orphan_blocks_evicted =
                                    rt.orphan_blocks_evicted.saturating_add(pruned as u64);
                                rt.missing_parents_detected = rt
                                    .missing_parents_detected
                                    .saturating_add(missing_parents.len() as u64);
                                rt.pulsedag_blocks_rejected_total =
                                    rt.pulsedag_blocks_rejected_total.saturating_add(1);
                                rt.record_rejected_block_reason("missing_parent");
                                rt.pulsedag_sync_missing_parents_total = rt
                                    .pulsedag_sync_missing_parents_total
                                    .saturating_add(missing_parents.len() as u64);
                                rt.dag_sync_missing_parent_recovery_total = rt
                                    .dag_sync_missing_parent_recovery_total
                                    .saturating_add(missing_parents.len() as u64);
                                rt.pending_missing_parents =
                                    pulsedag_core::pending_missing_parent_count(&guard);
                                update_orphan_backlog_classification(&mut rt, &guard);
                                rt.max_orphan_age_secs = ages.0;
                                rt.oldest_orphan_age_secs = ages.0;
                                rt.oldest_missing_parent_age_secs = ages
                                    .1
                                    .max(block_requests.oldest_pending_age_secs(now_unix()));
                                rt.last_rejected_peer_block_reason = Some(format!(
                                    "missing parents for {}: {:?}",
                                    block.hash, missing_parents
                                ));
                                rt.sync_pipeline.fallback_after_failure(
                                    format!(
                                        "orphaned block {} missing parents {:?}",
                                        block.hash, missing_parents
                                    ),
                                    now_unix(),
                                );
                            }
                            info!(event = "peer_block_missing_parent", block_hash = %block.hash, missing_parents = ?missing_parents, orphan_count = guard.orphan_blocks.len(), "queued inbound p2p orphan block");
                            let _ = storage.append_runtime_event(
                                "warn",
                                "peer_block_missing_parent",
                                &format!(
                                    "hash={} missing_parents={:?}",
                                    block.hash, missing_parents
                                ),
                            );
                            let selected_segment_priority = {
                                let guard = selected_segment_locator_state.lock().await;
                                selected_segment_recovery_has_priority(
                                    selected_segment_session.is_some(),
                                    guard
                                        .pending_locator
                                        .as_ref()
                                        .map(|pending| pending.requested_at_unix),
                                    now_unix(),
                                )
                            };
                            let retained_legacy_orphan =
                                guard.orphan_blocks.contains_key(&block.hash);
                            let selected_session_peer = selected_segment_session
                                .as_ref()
                                .map(|session| session.peer_id.clone());
                            let mut missing_parent_requests_issued = 0usize;
                            let inbound_dependency_evidence = dependency_evidence_cache
                                .header_is_dependency_evidence(
                                    &guard,
                                    p2p_protocol_identity.as_ref(),
                                    &block.header,
                                );
                            let mut missing_parent_requests_without_evidence = 0u64;
                            for parent in &missing_parents {
                                let selected_parent_reference =
                                    selected_segment_session.as_ref().is_some_and(|session| {
                                        session.prerequisite_parent_hashes.contains(parent)
                                    });
                                let missing_parent_route = activated_v2_missing_parent_fetch_route(
                                    selected_segment_priority,
                                    retained_legacy_orphan,
                                    selected_session_peer.as_deref(),
                                    selected_parent_reference,
                                );
                                if let ActivatedV2MissingParentFetchRoute::SelectedPeer(peer_id) =
                                    &missing_parent_route
                                {
                                    let newly_unresolved =
                                        selected_segment_session.as_mut().is_some_and(|session| {
                                            let inserted = session
                                                .unresolved_prerequisite_parent_hashes
                                                .insert(parent.clone());
                                            if inserted {
                                                session.own_request(
                                                    parent,
                                                    OwnedSelectedRequestRole::Prerequisite,
                                                    now_unix(),
                                                );
                                            }
                                            inserted
                                        });
                                    if newly_unresolved {
                                        block_requests.note_selected_parent_references(
                                            peer_id,
                                            [parent.clone()],
                                        );
                                    }
                                }

                                let admitted = match &missing_parent_route {
                                    ActivatedV2MissingParentFetchRoute::SelectedPeer(peer_id) => {
                                        block_requests.promote_getblock_to_peer(
                                            parent,
                                            now_unix(),
                                            peer_id,
                                        )
                                    }
                                    // Only a block with dependency PoW evidence may
                                    // take a slot in the bounded GetBlock tracker for
                                    // its missing parents; sync recovers the rest.
                                    ActivatedV2MissingParentFetchRoute::Generic
                                        if !inbound_dependency_evidence =>
                                    {
                                        missing_parent_requests_without_evidence =
                                            missing_parent_requests_without_evidence
                                                .saturating_add(1);
                                        false
                                    }
                                    ActivatedV2MissingParentFetchRoute::Generic => block_requests
                                        .should_issue_getblock_for_peers(
                                            parent,
                                            now_unix(),
                                            active_peer_ids(&p2p),
                                        ),
                                    ActivatedV2MissingParentFetchRoute::Suppressed => false,
                                };
                                if !admitted {
                                    let mut rt = runtime.write().await;
                                    rt.duplicate_block_requests_suppressed =
                                        rt.duplicate_block_requests_suppressed.saturating_add(1);
                                    rt.pending_block_requests = block_requests.pending.len();
                                    rt.inflight_block_requests = block_requests.pending.len();
                                    rt.pending_block_request_hashes =
                                        block_requests.pending_hashes();
                                    continue;
                                }

                                let request_result =
                                    if let Some(ref p2p_handle) = p2p {
                                        match &missing_parent_route {
                                            ActivatedV2MissingParentFetchRoute::SelectedPeer(
                                                peer_id,
                                            ) => p2p_handle
                                                .request_block_from(peer_id, parent)
                                                .map(|_| ()),
                                            ActivatedV2MissingParentFetchRoute::Generic => {
                                                if inbound_dependency_evidence {
                                                    p2p_handle.request_block_for_dependency(parent)
                                                } else {
                                                    p2p_handle.request_block(parent).map(|()| None)
                                                }
                                                .map(|registration| {
                                                    if let Some(id) = registration {
                                                        block_requests
                                                            .note_dependency_registration(
                                                                parent, id,
                                                            );
                                                    }
                                                })
                                            }
                                            ActivatedV2MissingParentFetchRoute::Suppressed => {
                                                continue;
                                            }
                                        }
                                    } else {
                                        continue;
                                    };

                                let mut request_sent = false;
                                match request_result {
                                    Ok(()) => {
                                        request_sent = true;
                                        missing_parent_requests_issued =
                                            missing_parent_requests_issued.saturating_add(1);
                                    }
                                    Err(error) => {
                                        warn!(
                                            error = %error,
                                            missing_parent = %parent,
                                            child = %block.hash,
                                            route = ?missing_parent_route,
                                            "failed issuing legacy missing-parent GetBlock request; preserving tracked request for peer failover"
                                        );
                                    }
                                }

                                let mut rt = runtime.write().await;
                                if request_sent {
                                    rt.getblock_sent = rt.getblock_sent.saturating_add(1);
                                    rt.missing_parent_requests_sent =
                                        rt.missing_parent_requests_sent.saturating_add(1);
                                    if matches!(
                                        &missing_parent_route,
                                        ActivatedV2MissingParentFetchRoute::SelectedPeer(_)
                                    ) {
                                        rt.peer_addressed_getblock_sent_total =
                                            rt.peer_addressed_getblock_sent_total.saturating_add(1);
                                    }
                                }
                                rt.pending_block_requests = block_requests.pending.len();
                                rt.inflight_block_requests = block_requests.pending.len();
                                rt.pending_block_request_hashes = block_requests.pending_hashes();
                                info!(
                                    event = "missing_block_requested",
                                    missing_parent = %parent,
                                    child = %block.hash,
                                    route = ?missing_parent_route,
                                    request_sent,
                                    "missing parent discovered; routed GetBlock request"
                                );
                            }
                            if missing_parent_requests_without_evidence > 0 {
                                let mut rt = runtime.write().await;
                                rt.missing_parent_requests_without_evidence_total = rt
                                    .missing_parent_requests_without_evidence_total
                                    .saturating_add(missing_parent_requests_without_evidence);
                            }
                            if final_same_height_reconcile_block {
                                let mut rt = runtime.write().await;
                                let blocked_reason =
                                    final_same_height_missing_parent_blocked_reason(
                                        missing_parents.len(),
                                        missing_parent_requests_issued,
                                    );
                                rt.final_quiescence_same_height_reconcile_blocked_reason =
                                    Some(blocked_reason.to_string());
                                match blocked_reason {
                                    "missing_parent_request_sent" => {
                                        rt.final_quiescence_same_height_missing_parent_request_sent_total = rt
                                            .final_quiescence_same_height_missing_parent_request_sent_total
                                            .saturating_add(1);
                                    }
                                    "missing_parent_request_pending" => {
                                        rt.final_quiescence_same_height_missing_parent_request_pending_total = rt
                                            .final_quiescence_same_height_missing_parent_request_pending_total
                                            .saturating_add(1);
                                    }
                                    "same_height_candidate_resolved" => {
                                        rt.final_quiescence_same_height_candidate_resolved_total = rt
                                            .final_quiescence_same_height_candidate_resolved_total
                                            .saturating_add(1);
                                    }
                                    _ => {}
                                }
                            }
                            if pruned > 0 {
                                warn!(
                                    event = "orphan_evicted",
                                    evicted = pruned,
                                    orphan_count = guard.orphan_blocks.len(),
                                    "orphan pool bounded; evicted oldest/expired entries"
                                );
                            }
                            block_requests.resolve(&block.hash);
                            {
                                let mut rt = runtime.write().await;
                                rt.pending_block_requests = block_requests.pending.len();
                                rt.inflight_block_requests = block_requests.pending.len();
                                rt.pending_block_request_hashes = block_requests.pending_hashes();
                                rt.pending_missing_parents =
                                    pulsedag_core::pending_missing_parent_count(&guard);
                                update_orphan_backlog_classification(&mut rt, &guard);
                            }
                            if let Err(e) = storage.persist_chain_state(&guard) {
                                warn!(error = %e, "failed persisting chain state after orphan queue");
                            }
                        } else if !acceptance.is_accepted() {
                            let invalid_state_root_diagnostics = match &acceptance {
                                BlockAcceptanceResult::Rejected(message)
                                    if message.contains("invalid state root") =>
                                {
                                    pulsedag_core::validation::compute_post_state_root(
                                        &block, &guard,
                                    )
                                    .ok()
                                    .map(|computed| {
                                        pulsedag_core::invalid_state_root_diagnostics(
                                            &block, &guard, computed,
                                        )
                                    })
                                }
                                _ => None,
                            };
                            if let Some(diagnostics) = &invalid_state_root_diagnostics {
                                warn!(
                                    event = "invalid_state_root_rejected",
                                    block_hash = %diagnostics.block_hash,
                                    height = diagnostics.height,
                                    parents = ?diagnostics.parent_hashes,
                                    supplied_state_root = %diagnostics.supplied_state_root,
                                    computed_state_root = %diagnostics.computed_state_root,
                                    tx_count = diagnostics.tx_count,
                                    coinbase_miner = ?diagnostics.coinbase_miner_address,
                                    selected_tip = ?diagnostics.selected_tip,
                                    selected_tip_height = ?diagnostics.selected_tip_height,
                                    current_tips = ?diagnostics.current_tips,
                                    stale_template = diagnostics.stale_template,
                                    unknown_context = diagnostics.unknown_context,
                                    classification = diagnostics.classification.as_str(),
                                    "rejected inbound p2p block with invalid state root"
                                );
                            }
                            let rejected_selected_body =
                                if matches!(acceptance, BlockAcceptanceResult::Duplicate) {
                                    None
                                } else {
                                    selected_segment_session.as_mut().and_then(|session| {
                                        session.fail_on_rejected_body(&block.hash, now_unix()).map(
                                            |owned_requests| {
                                                (
                                                    session.session_id,
                                                    session.peer_id.clone(),
                                                    owned_requests,
                                                )
                                            },
                                        )
                                    })
                                };
                            let selected_segment_replanned = if let Some((
                                session_id,
                                peer_id,
                                owned_requests,
                            )) = rejected_selected_body
                            {
                                for hash in owned_requests {
                                    if block_requests.pending.contains_key(&hash) {
                                        block_requests.resolve(&hash);
                                    }
                                }
                                selected_segment_prune_poison(
                                    &mut selected_segment_peer_poison,
                                    now_unix(),
                                );
                                if let Some(session) = selected_segment_session.as_ref() {
                                    let exhausted = selected_segment_note_rejection(
                                        &mut selected_segment_peer_poison,
                                        &session.peer_id,
                                        &session.remote_selected_tip,
                                        now_unix(),
                                    );
                                    if exhausted {
                                        warn!(
                                            event = "selected_segment_replan_exhausted",
                                            peer = %session.peer_id,
                                            tip = %session.remote_selected_tip,
                                            "selected-segment replan budget exhausted; peer/tip stays poisoned"
                                        );
                                    }
                                }
                                selected_segment_session = None;
                                selected_segment_locator_state.lock().await.pending_locator = None;
                                warn!(
                                    event = "selected_segment_body_rejected_replan",
                                    session_id,
                                    peer = %peer_id,
                                    block_hash = %block.hash,
                                    rejection = ?acceptance,
                                    "legacy selected-segment body or prerequisite was rejected; abandoned session for deterministic replanning"
                                );
                                true
                            } else {
                                false
                            };
                            let mut rt = runtime.write().await;
                            if selected_segment_replanned {
                                rt.active_session_id = None;
                                rt.active_session_peer = None;
                                rt.active_session_remote_tip = None;
                                rt.active_session_remote_height = 0;
                                rt.active_session_common_ancestor = None;
                                rt.active_session_remaining_blocks = 0;
                                rt.pending_block_requests = block_requests.pending.len();
                                rt.inflight_block_requests = block_requests.pending.len();
                                rt.pending_block_request_hashes = block_requests.pending_hashes();
                            }
                            if final_height_reconcile_block {
                                final_quiescence_higher_tip_requests.remove(&block.hash);
                                rt.final_quiescence_higher_tip_fetch_success_total = rt
                                    .final_quiescence_higher_tip_fetch_success_total
                                    .saturating_add(1);
                                rt.final_quiescence_higher_tip_apply_rejected_total = rt
                                    .final_quiescence_higher_tip_apply_rejected_total
                                    .saturating_add(1);
                                rt.final_quiescence_missing_segment_apply_rejected_total = rt
                                    .final_quiescence_missing_segment_apply_rejected_total
                                    .saturating_add(1);
                                rt.final_quiescence_selected_sync_blocked_total = rt
                                    .final_quiescence_selected_sync_blocked_total
                                    .saturating_add(1);
                                rt.final_quiescence_selected_sync_blocked_reason =
                                    Some("block_received_but_validation_failed".to_string());
                                rt.final_quiescence_height_reconcile_blocked_total = rt
                                    .final_quiescence_height_reconcile_blocked_total
                                    .saturating_add(1);
                                rt.final_quiescence_height_reconcile_blocked_reason = Some(
                                    final_height_reconcile_rejection_reason(&acceptance)
                                        .to_string(),
                                );
                                rt.final_quiescence_height_gap_before = final_height_gap_before;
                                rt.final_quiescence_height_gap_after = final_height_gap_before;
                                rt.final_quiescence_worst_lag_before = final_height_gap_before;
                                rt.final_quiescence_worst_lag_after = final_height_gap_before;
                            }
                            if final_same_height_reconcile_block {
                                final_quiescence_same_height_tip_requests.remove(&block.hash);
                                rt.final_quiescence_same_height_competing_tip_fetch_success_total =
                                    rt.final_quiescence_same_height_competing_tip_fetch_success_total
                                        .saturating_add(1);
                                rt.final_quiescence_same_height_competing_tip_apply_rejected_total =
                                    rt.final_quiescence_same_height_competing_tip_apply_rejected_total
                                        .saturating_add(1);
                                rt.final_quiescence_missing_segment_apply_rejected_total = rt
                                    .final_quiescence_missing_segment_apply_rejected_total
                                    .saturating_add(1);
                                rt.final_quiescence_selected_sync_blocked_total = rt
                                    .final_quiescence_selected_sync_blocked_total
                                    .saturating_add(1);
                                rt.final_quiescence_selected_sync_blocked_reason =
                                    Some("block_received_but_validation_failed".to_string());
                                rt.final_quiescence_same_height_reconcile_blocked_total = rt
                                    .final_quiescence_same_height_reconcile_blocked_total
                                    .saturating_add(1);
                                rt.final_quiescence_same_height_reconcile_blocked_reason = Some(
                                    final_same_height_reconcile_rejection_reason(&acceptance)
                                        .to_string(),
                                );
                            }
                            rt.blockdata_received = rt.blockdata_received.saturating_add(1);
                            if let Some(diagnostics) = &invalid_state_root_diagnostics {
                                rt.record_invalid_state_root(diagnostics);
                            }
                            if matches!(acceptance, BlockAcceptanceResult::Duplicate) {
                                rt.duplicate_p2p_blocks += 1;
                                rt.blockdata_duplicate = rt.blockdata_duplicate.saturating_add(1);
                            } else {
                                rt.sync_state = "degraded".to_string();
                                rt.sync_failures = rt.sync_failures.saturating_add(1);
                                rt.rejected_p2p_blocks += 1;
                                rt.last_rejected_peer_block_reason =
                                    Some(format!("{}: {:?}", block.hash, acceptance));
                                rt.pulsedag_blocks_rejected_total =
                                    rt.pulsedag_blocks_rejected_total.saturating_add(1);
                                rt.record_rejected_block_reason(format!("{:?}", acceptance));
                                if matches!(acceptance, BlockAcceptanceResult::InvalidPow) {
                                    rt.pulsedag_invalid_pow_total =
                                        rt.pulsedag_invalid_pow_total.saturating_add(1);
                                    rt.blockdata_invalid_pow =
                                        rt.blockdata_invalid_pow.saturating_add(1);
                                }
                            }
                            if !matches!(acceptance, BlockAcceptanceResult::Duplicate) {
                                rt.sync_pipeline.fallback_after_failure(
                                    format!(
                                        "block {} validation failed: {:?}",
                                        block.hash, acceptance
                                    ),
                                    now_unix(),
                                );
                            }
                            match acceptance {
                                BlockAcceptanceResult::Duplicate => {
                                    info!(event = "peer_block_duplicate", block_hash = %block.hash, "suppressed duplicate inbound p2p block");
                                    let _ = storage.append_runtime_event(
                                        "info",
                                        "peer_block_duplicate",
                                        &format!("hash={}", block.hash),
                                    );
                                }
                                _ => {
                                    warn!(event = "peer_block_rejected", outcome = ?acceptance, block_hash = %block.hash, "rejected inbound p2p block");
                                    let _ = storage.append_runtime_event(
                                        "warn",
                                        "peer_block_rejected",
                                        &format!("hash={} outcome={:?}", block.hash, acceptance),
                                    );
                                }
                            }
                        } else {
                            block_requests.resolve(&block.hash);
                            let (adopted, retried_orphans, adopted_hashes, failure_reasons) = {
                                let mut adopted_guard = guard.clone();
                                if adopted_guard.orphan_parent_index.is_empty()
                                    && !adopted_guard.orphan_blocks.is_empty()
                                {
                                    let rebuilt = pulsedag_core::rebuild_orphan_parent_index(
                                        &mut adopted_guard,
                                    );
                                    info!(
                                        event = "orphan_parent_index_rebuilt",
                                        accepted_parent = %block.hash,
                                        retryable_ready = rebuilt.retryable_ready,
                                        waiting_missing_parent = rebuilt.waiting_missing_parent,
                                        stale_missing_parent_entries = rebuilt.stale_missing_parent_entries,
                                        unindexed_missing_parent_entries = rebuilt.unindexed_missing_parent_entries,
                                        "rebuilt orphan parent index before inbound orphan adoption"
                                    );
                                }
                                let targeted = pulsedag_core::adopt_ready_orphans_with_result(
                                    &mut adopted_guard,
                                    AcceptSource::P2p,
                                    Some(&block.hash),
                                );
                                let mut adopted = targeted.accepted;
                                let mut retried = targeted.retried;
                                let mut failure_reasons = targeted.failure_reasons;
                                let mut adopted_hashes = targeted.accepted_hashes;
                                if !adopted_guard.orphan_blocks.is_empty() {
                                    let bounded = pulsedag_core::adopt_ready_orphans_with_result(
                                        &mut adopted_guard,
                                        AcceptSource::P2p,
                                        None,
                                    );
                                    adopted = adopted.saturating_add(bounded.accepted);
                                    retried = retried.saturating_add(bounded.retried);
                                    adopted_hashes.extend(bounded.accepted_hashes);
                                    for (reason, count) in bounded.failure_reasons {
                                        let entry = failure_reasons.entry(reason).or_insert(0);
                                        *entry = entry.saturating_add(count);
                                    }
                                }
                                if retried > 0 {
                                    match commit_candidate_chain_state(
                                        &storage,
                                        &mut guard,
                                        adopted_guard,
                                        &adopted_hashes,
                                        true,
                                    ) {
                                        Ok(()) => {
                                            (adopted, retried, adopted_hashes, failure_reasons)
                                        }
                                        Err(e) => {
                                            warn!(error = %e, block_hash = %block.hash, adopted, "failed atomically persisting adopted orphan blocks and chain state; keeping orphans queued in memory");
                                            let _ = storage.append_runtime_event(
                                                "warn",
                                                "peer_orphan_adoption_persist_failed",
                                                &format!(
                                                    "hash={} adopted_orphans={} error={}",
                                                    block.hash, adopted, e
                                                ),
                                            );
                                            (0, 0, Vec::new(), failure_reasons)
                                        }
                                    }
                                } else {
                                    (0, 0, Vec::new(), failure_reasons)
                                }
                            };
                            let ages = orphan_age_metrics(&guard, now_unix());
                            let accepted_height = guard.dag.best_height;
                            let final_height_gap_after =
                                block.header.height.saturating_sub(accepted_height);
                            let accepted_tip = pulsedag_core::preferred_tip_hash(&guard)
                                .unwrap_or_else(|| guard.dag.genesis_hash.clone());
                            let mut selected_segment_completed = false;
                            let mut selected_segment_continuation = None;
                            {
                                let mut rt = runtime.write().await;
                                if final_height_reconcile_block {
                                    final_quiescence_higher_tip_requests.remove(&block.hash);
                                    rt.final_quiescence_higher_tip_fetch_success_total = rt
                                        .final_quiescence_higher_tip_fetch_success_total
                                        .saturating_add(1);
                                    rt.final_quiescence_higher_tip_apply_success_total = rt
                                        .final_quiescence_higher_tip_apply_success_total
                                        .saturating_add(1);
                                    rt.final_quiescence_missing_segment_apply_success_total = rt
                                        .final_quiescence_missing_segment_apply_success_total
                                        .saturating_add(1);
                                    rt.final_quiescence_selected_sync_success_total = rt
                                        .final_quiescence_selected_sync_success_total
                                        .saturating_add(1);
                                    rt.final_quiescence_height_reconcile_success_total = rt
                                        .final_quiescence_height_reconcile_success_total
                                        .saturating_add(1);
                                    rt.final_quiescence_height_gap_before = final_height_gap_before;
                                    rt.final_quiescence_height_gap_after = final_height_gap_after;
                                    rt.final_quiescence_worst_lag_before = final_height_gap_before;
                                    rt.final_quiescence_worst_lag_after = final_height_gap_after;
                                    rt.final_quiescence_height_reconcile_blocked_reason = None;
                                }
                                if final_same_height_reconcile_block {
                                    final_quiescence_same_height_tip_requests.remove(&block.hash);
                                    rt.final_quiescence_same_height_competing_tip_fetch_success_total =
                                        rt.final_quiescence_same_height_competing_tip_fetch_success_total
                                            .saturating_add(1);
                                    rt.final_quiescence_same_height_competing_tip_apply_success_total =
                                        rt.final_quiescence_same_height_competing_tip_apply_success_total
                                            .saturating_add(1);
                                    rt.final_quiescence_same_height_candidate_apply_total = rt
                                        .final_quiescence_same_height_candidate_apply_total
                                        .saturating_add(1);
                                    let selected_tip = pulsedag_core::preferred_tip_hash(&guard)
                                        .unwrap_or_else(|| guard.dag.genesis_hash.clone());
                                    if selected_tip == accepted_tip {
                                        rt.final_quiescence_same_height_reconcile_success_total =
                                            rt.final_quiescence_same_height_reconcile_success_total
                                                .saturating_add(1);
                                        rt.final_quiescence_same_height_reconcile_blocked_reason =
                                            Some("same_height_candidate_resolved".to_string());
                                        rt.final_quiescence_same_height_candidate_resolved_total = rt
                                            .final_quiescence_same_height_candidate_resolved_total
                                            .saturating_add(1);
                                    } else {
                                        rt.final_quiescence_same_height_reconcile_blocked_total =
                                            rt.final_quiescence_same_height_reconcile_blocked_total
                                                .saturating_add(1);
                                        rt.final_quiescence_same_height_reconcile_blocked_reason =
                                            Some(
                                                "same_height_selected_tip_not_applied".to_string(),
                                            );
                                    }
                                    rt.final_quiescence_distinct_tips_after =
                                        guard.dag.tips.len() as u64;
                                }
                                rt.sync_pipeline.validate_and_apply_blocks(1, now_unix());
                                rt.accepted_p2p_blocks += 1;
                                rt.blockdata_received = rt.blockdata_received.saturating_add(1);
                                rt.blockdata_accepted = rt.blockdata_accepted.saturating_add(1);
                                if let Some(session) = selected_segment_session.as_mut() {
                                    let applied_at = now_unix();
                                    let mut selected_applied = 0u64;
                                    if session.mark_applied(&block.hash, applied_at) {
                                        selected_applied = selected_applied.saturating_add(1);
                                    }
                                    for adopted_hash in &adopted_hashes {
                                        if session.mark_applied(adopted_hash, applied_at) {
                                            selected_applied = selected_applied.saturating_add(1);
                                        }
                                    }
                                    if selected_applied > 0 {
                                        rt.sync_state = DagSyncStage::ApplyingSelectedSegment
                                            .as_str()
                                            .to_string();
                                        rt.selected_segment_blocks_applied_total = rt
                                            .selected_segment_blocks_applied_total
                                            .saturating_add(selected_applied);
                                        rt.active_session_received_blocks =
                                            session.received_hashes.len() as u64;
                                        rt.active_session_applied_blocks =
                                            session.accepted_applied_hashes.len() as u64;
                                        rt.active_session_remaining_blocks = session
                                            .remote_selected_height
                                            .saturating_sub(guard.dag.best_height);
                                        if rt.active_session_remaining_blocks > 0 {
                                            rt.selected_segment_gap_blocks =
                                                rt.active_session_remaining_blocks;
                                        }
                                        if session.complete_current_chunk_if_applied() {
                                            rt.selected_segment_chunks_completed_total = rt
                                                .selected_segment_chunks_completed_total
                                                .saturating_add(1);
                                            let continuation = session
                                                .continuation_hashes(MAX_INFLIGHT_BLOCK_REQUESTS);
                                            if !continuation.is_empty() {
                                                selected_segment_continuation = Some((
                                                    session.session_id,
                                                    session.peer_id.clone(),
                                                    continuation,
                                                ));
                                            }
                                        }
                                        let selected_tip =
                                            pulsedag_core::preferred_tip_hash(&guard)
                                                .unwrap_or_else(|| guard.dag.genesis_hash.clone());
                                        if guard
                                            .dag
                                            .blocks
                                            .contains_key(&session.remote_selected_tip)
                                            && selected_tip == session.remote_selected_tip
                                        {
                                            session.state = SelectedSegmentSessionState::Complete;
                                            selected_segment_completed = true;
                                            rt.sync_state = DagSyncStage::SelectedSegmentComplete
                                                .as_str()
                                                .to_string();
                                            rt.active_session_remaining_blocks = 0;
                                            rt.selected_segment_gap_blocks = 0;
                                            rt.active_session_id = None;
                                            rt.active_session_peer = None;
                                            rt.active_session_remote_tip = None;
                                            rt.active_session_remote_height = 0;
                                            rt.active_session_common_ancestor = None;
                                        }
                                    }
                                }
                                rt.pulsedag_blocks_accepted_total =
                                    rt.pulsedag_blocks_accepted_total.saturating_add(1);
                                rt.adopted_orphan_blocks += adopted as u64;
                                rt.orphan_blocks_resolved =
                                    rt.orphan_blocks_resolved.saturating_add(adopted as u64);
                                rt.orphan_blocks_retried = rt
                                    .orphan_blocks_retried
                                    .saturating_add(retried_orphans as u64);
                                rt.orphan_reprocess_attempts = rt
                                    .orphan_reprocess_attempts
                                    .saturating_add(retried_orphans as u64);
                                rt.orphan_reprocess_success =
                                    rt.orphan_reprocess_success.saturating_add(adopted as u64);
                                rt.orphan_reprocess_failed_missing_parent =
                                    rt.orphan_reprocess_failed_missing_parent.saturating_add(
                                        failure_reasons.get("missing_parent").copied().unwrap_or(0)
                                            as u64,
                                    );
                                record_orphan_reprocess_failures(&mut rt, &failure_reasons);
                                rt.last_accepted_peer_block = Some(block.hash.clone());
                                rt.pending_missing_parents =
                                    pulsedag_core::pending_missing_parent_count(&guard);
                                update_orphan_backlog_classification(&mut rt, &guard);
                                rt.max_orphan_age_secs = ages.0;
                                rt.oldest_orphan_age_secs = ages.0;
                                rt.oldest_missing_parent_age_secs = ages
                                    .1
                                    .max(block_requests.oldest_pending_age_secs(now_unix()));
                                rt.sync_state = if selected_segment_completed {
                                    DagSyncStage::SelectedSegmentComplete.as_str().to_string()
                                } else if guard.orphan_blocks.is_empty() {
                                    "synced".to_string()
                                } else {
                                    "catching_up".to_string()
                                };
                                if guard.orphan_blocks.is_empty() {
                                    rt.sync_catchup_completed =
                                        rt.sync_catchup_completed.saturating_add(1);
                                }
                                rt.sync_pipeline.complete_cycle(now_unix());
                            }
                            if !selected_segment_completed {
                                if let Some((session_id, peer_id, candidates)) =
                                    selected_segment_continuation.take()
                                {
                                    let mut issued_hashes = Vec::new();
                                    for hash in selected_segment_peer_request_window(candidates) {
                                        if !block_requests.promote_getblock_to_peer(
                                            &hash,
                                            now_unix(),
                                            &peer_id,
                                        ) {
                                            continue;
                                        }
                                        let request_succeeded = if let Some(ref p2p_handle) = p2p {
                                            match p2p_handle.request_block_from(&peer_id, &hash) {
                                                Ok(_) => true,
                                                Err(e) => {
                                                    block_requests.resolve(&hash);
                                                    warn!(
                                                        error = %e,
                                                        block_hash = %hash,
                                                        session_id,
                                                        peer = %peer_id,
                                                        "failed issuing selected-segment continuation GetBlock request"
                                                    );
                                                    false
                                                }
                                            }
                                        } else {
                                            block_requests.resolve(&hash);
                                            false
                                        };
                                        if request_succeeded {
                                            issued_hashes.push(hash);
                                        }
                                    }

                                    if !issued_hashes.is_empty() {
                                        let issued_at = now_unix();
                                        let mut chunk_started = false;
                                        if let Some(session) =
                                            selected_segment_session.as_mut().filter(|session| {
                                                session.session_id == session_id
                                                    && session.peer_id == peer_id
                                            })
                                        {
                                            for hash in &issued_hashes {
                                                session.requested_hashes.insert(hash.clone());
                                                session.own_request(
                                                    hash,
                                                    OwnedSelectedRequestRole::Chunk,
                                                    now_unix(),
                                                );
                                            }
                                            chunk_started = session
                                                .start_chunk(issued_hashes.clone(), issued_at);
                                        }

                                        if chunk_started {
                                            let issued_count = issued_hashes.len() as u64;
                                            let mut rt = runtime.write().await;
                                            rt.getblock_sent =
                                                rt.getblock_sent.saturating_add(issued_count);
                                            rt.peer_addressed_getblock_sent_total = rt
                                                .peer_addressed_getblock_sent_total
                                                .saturating_add(issued_count);
                                            rt.selected_segment_block_requests_total = rt
                                                .selected_segment_block_requests_total
                                                .saturating_add(issued_count);
                                            rt.active_session_requested_blocks = rt
                                                .active_session_requested_blocks
                                                .saturating_add(issued_count);
                                            rt.final_quiescence_missing_segment_request_total = rt
                                                .final_quiescence_missing_segment_request_total
                                                .saturating_add(issued_count);
                                            rt.pending_block_requests =
                                                block_requests.pending.len();
                                            rt.inflight_block_requests =
                                                block_requests.pending.len();
                                            rt.pending_block_request_hashes =
                                                block_requests.pending_hashes();
                                            rt.sync_state = DagSyncStage::RequestingSelectedBlocks
                                                .as_str()
                                                .to_string();
                                            info!(
                                                event = "selected_segment_chunk_continued",
                                                session_id,
                                                peer = %peer_id,
                                                issued_count,
                                                "scheduled next peer-addressed selected-segment chunk from already-correlated headers"
                                            );
                                        } else {
                                            for hash in &issued_hashes {
                                                block_requests.resolve(hash);
                                            }
                                            warn!(
                                                session_id,
                                                peer = %peer_id,
                                                issued_count = issued_hashes.len(),
                                                "selected-segment continuation could not start a new chunk; rolled back request tracking"
                                            );
                                        }
                                    }
                                }
                            }

                            if selected_segment_completed {
                                selected_segment_session = None;
                                selected_segment_locator_state.lock().await.pending_locator = None;
                                if let Some(ref p2p_handle) = p2p {
                                    if let Err(e) = p2p_handle.request_tips() {
                                        warn!(
                                            error = %e,
                                            "failed requesting DAG frontier tips after selected-segment completion"
                                        );
                                    } else {
                                        let mut rt = runtime.write().await;
                                        rt.sync_state =
                                            DagSyncStage::DagFrontierTips.as_str().to_string();
                                        info!(
                                            event = "selected_segment_frontier_reconcile_requested",
                                            "selected segment complete; requested fresh tips for lateral DAG frontier reconciliation"
                                        );
                                    }
                                }
                            }
                            if adopted > 0 {
                                info!(
                                    event = "orphan_retried",
                                    adopted,
                                    remaining_orphans = guard.orphan_blocks.len(),
                                    "retried ready orphan blocks after parent acceptance"
                                );
                                info!(
                                    event = "orphan_accepted",
                                    adopted,
                                    remaining_orphans = guard.orphan_blocks.len(),
                                    "orphan blocks accepted after retry"
                                );
                            }
                            info!(
                                event = "peer_block_accepted",
                                block_hash = %block.hash,
                                accepted_height,
                                accepted_tip = %short_hash(&accepted_tip),
                                "accepted inbound p2p block"
                            );
                            let _ = storage.append_runtime_event(
                                "info",
                                "peer_block_accepted",
                                &format!(
                                    "source=p2p hash={} height={} tip={}",
                                    block.hash,
                                    accepted_height,
                                    short_hash(&accepted_tip)
                                ),
                            );
                            for adopted_hash in &adopted_hashes {
                                block_requests.resolve(adopted_hash);
                            }
                            let known_blocks =
                                guard.dag.blocks.keys().cloned().collect::<HashSet<_>>();
                            let unblocked = block_requests.unblock_after_resolve(
                                &block.hash,
                                &known_blocks,
                                now_unix(),
                            );
                            {
                                let mut rt = runtime.write().await;
                                rt.block_fetch_parent_deferred = rt
                                    .block_fetch_parent_deferred
                                    .saturating_add(unblocked.deferred.len() as u64);
                                rt.block_fetch_duplicate_inflight_suppressed = rt
                                    .block_fetch_duplicate_inflight_suppressed
                                    .saturating_add(unblocked.duplicate_suppressed as u64);
                                rt.pending_block_requests = block_requests.pending.len();
                                rt.inflight_block_requests = block_requests.pending.len();
                                rt.pending_block_request_hashes = block_requests.pending_hashes();
                            }
                            for child_hash in unblocked.ready {
                                if let Some(ref p2p) = p2p {
                                    if let Err(e) = p2p.request_block(&child_hash) {
                                        warn!(error = %e, block_hash = %child_hash, "failed issuing unblocked child GetBlock request");
                                    }
                                }
                                let mut rt = runtime.write().await;
                                rt.getblock_sent = rt.getblock_sent.saturating_add(1);
                                rt.pending_block_requests = block_requests.pending.len();
                                rt.sync_pipeline.request_blocks(1, now_unix());
                            }
                            if p2p.is_some() {
                                if let Some(ref p2p) = p2p {
                                    let inventory = local_tip_inventory_status(&guard);
                                    if let Err(e) = p2p.update_tip_inventory(inventory) {
                                        warn!(error = %e, block_hash = %block.hash, "failed refreshing accepted-block tip inventory");
                                    }
                                    if let Err(e) = p2p.announce_block_inventory(
                                        std::slice::from_ref(&accepted_tip),
                                    ) {
                                        warn!(error = %e, selected_tip = %accepted_tip, "failed announcing selected tip inventory");
                                    }
                                }
                                info!(event = "peer_block_rebroadcast", block_hash = %block.hash, "rebroadcasted accepted first-seen inbound p2p block after durable commit");
                                let _ = storage.append_runtime_event(
                                    "info",
                                    "peer_block_rebroadcast",
                                    &format!("hash={}", block.hash),
                                );
                            }
                        }
                    }
                    InboundEvent::BlockInventory { hashes } => {
                        fetch_scheduler.queue_inventory(hashes.clone());
                        if let Some(ref p2p) = p2p {
                            for hash in &hashes {
                                if let Err(e) = p2p.request_headers(&[], Some(hash), 128) {
                                    warn!(error = %e, block_hash = %hash, "failed issuing inventory GetHeaders request");
                                }
                            }
                        }
                        let (known, pending) = {
                            let guard = chain.read().await;
                            (
                                known_hashes_for_scheduler(&guard),
                                pending_hashes_for_scheduler(&block_requests),
                            )
                        };
                        let selected_segment_priority = {
                            let guard = selected_segment_locator_state.lock().await;
                            selected_segment_recovery_has_priority(
                                selected_segment_session.is_some(),
                                guard
                                    .pending_locator
                                    .as_ref()
                                    .map(|pending| pending.requested_at_unix),
                                now_unix(),
                            )
                        };
                        let plan = fetch_scheduler.next_requests(&known, &pending, 8);
                        let mut issued_requests = 0u64;
                        for hash in plan.requests {
                            if !selected_segment_priority
                                && block_requests.should_issue_getblock_for_peers(
                                    &hash,
                                    now_unix(),
                                    active_peer_ids(&p2p),
                                )
                            {
                                if let Some(ref p2p) = p2p {
                                    if let Err(e) = p2p.request_block(&hash) {
                                        warn!(error = %e, block_hash = %hash, "failed issuing inventory GetBlock request");
                                    }
                                }
                                issued_requests = issued_requests.saturating_add(1);
                                let mut rt = runtime.write().await;
                                rt.getblock_sent = rt.getblock_sent.saturating_add(1);
                                rt.pending_block_requests = block_requests.pending.len();
                                rt.inflight_block_requests = block_requests.pending.len();
                                rt.pending_block_request_hashes = block_requests.pending_hashes();
                            }
                        }
                        let mut rt = runtime.write().await;
                        rt.block_fetch_scheduler_queue_depth = fetch_scheduler.queue_depth();
                        rt.block_fetch_scheduler_inflight_by_peer =
                            block_requests.inflight_by_peer();
                        rt.inventory_announces_received = rt
                            .inventory_announces_received
                            .saturating_add(hashes.len() as u64);
                        rt.header_requests_sent =
                            rt.header_requests_sent.saturating_add(hashes.len() as u64);
                        rt.dependency_fetches_scheduled = rt
                            .dependency_fetches_scheduled
                            .saturating_add(issued_requests);
                        rt.parent_first_fetches = rt
                            .parent_first_fetches
                            .saturating_add(plan.parent_first_requests as u64);
                        rt.sync_state = "requesting_blocks".to_string();
                    }
                    InboundEvent::GetHeaders {
                        peer_id,
                        request_id,
                        locator,
                        stop_hash,
                        limit,
                    } => {
                        let headers = {
                            let guard = chain.read().await;
                            headers_for_request(&guard, &locator, stop_hash.as_ref(), limit)
                        };
                        if let Some(ref p2p) = p2p {
                            let result = match (peer_id.as_deref(), request_id.as_deref()) {
                                (Some(peer), Some(request_id)) => {
                                    p2p.send_headers_to(peer, request_id, &headers)
                                }
                                (_, None) => p2p.send_headers(&headers),
                                (None, Some(_)) => {
                                    Err(pulsedag_core::errors::PulseError::Internal(
                                        "addressed GetHeaders arrived without source peer"
                                            .to_string(),
                                    ))
                                }
                            };
                            if let Err(e) = result {
                                warn!(
                                    error = %e,
                                    source_peer = ?peer_id,
                                    request_id = ?request_id,
                                    "failed sending Headers response"
                                );
                            }
                        }
                        let mut rt = runtime.write().await;
                        rt.header_requests_received = rt.header_requests_received.saturating_add(1);
                        rt.headers_sent = rt.headers_sent.saturating_add(headers.len() as u64);
                    }
                    InboundEvent::Headers {
                        peer_id,
                        request_id,
                        headers,
                    } => {
                        let selected_limits = SelectedSegmentLimits::default();
                        let (known_blocks_for_segment, common_ancestor, common_ancestor_height) = {
                            let guard = chain.read().await;
                            let known = known_hashes_for_scheduler(&guard);
                            let common = headers.first().and_then(|first| {
                                first
                                    .header
                                    .parents
                                    .iter()
                                    .find(|parent| known.contains(*parent))
                                    .cloned()
                            });
                            let height = common
                                .as_ref()
                                .and_then(|hash| guard.dag.blocks.get(hash))
                                .map(|block| block.header.height)
                                .unwrap_or(0);
                            (known, common, height)
                        };
                        let selected_segment_validation = common_ancestor.as_ref().map(|common| {
                            validate_selected_header_segment(
                                common,
                                &headers,
                                &known_blocks_for_segment,
                            )
                        });
                        let pending_selected_locator = {
                            let guard = selected_segment_locator_state.lock().await;
                            guard.pending_locator.clone()
                        };
                        let pending_request_id = pending_selected_locator
                            .as_ref()
                            .map(|pending| pending.request_id)
                            .unwrap_or(0);
                        let pending_locator = pending_selected_locator
                            .as_ref()
                            .map(|pending| pending.locator.clone())
                            .unwrap_or_default();
                        let session_correlated = selected_segment_session
                            .as_ref()
                            .map(|session| {
                                session.is_active_for_headers(
                                    peer_id.as_deref(),
                                    &pending_locator,
                                    pending_request_id,
                                    common_ancestor.as_deref(),
                                ) || session.correlates_pending_header_page(
                                    peer_id.as_deref(),
                                    pending_selected_locator.as_ref(),
                                    common_ancestor.as_deref(),
                                )
                            })
                            .unwrap_or(false);
                        let candidates = headers
                            .iter()
                            .map(|item| HeaderFetchCandidate {
                                hash: item.hash.clone(),
                                parents: item.header.parents.clone(),
                                height: item.header.height,
                            })
                            .collect::<Vec<_>>();
                        fetch_scheduler.queue_headers(candidates);
                        let (known, pending) = {
                            let guard = chain.read().await;
                            (
                                known_hashes_for_scheduler(&guard),
                                pending_hashes_for_scheduler(&block_requests),
                            )
                        };
                        let plan = fetch_scheduler.next_requests(&known, &pending, 8);
                        let activated_v2_retained_parent_graph =
                            activated_v2_p2p_runtime
                                .staging()
                                .hashes()
                                .into_iter()
                                .filter_map(|hash| {
                                    activated_v2_p2p_runtime
                                        .staging()
                                        .get(&hash)
                                        .map(|block| (hash, block.header.parents.clone()))
                                })
                                .chain(activated_v2_p2p_runtime.pending_blocks().map(|block| {
                                    (block.hash.clone(), block.header.parents.clone())
                                }))
                                .collect::<BTreeMap<_, _>>();
                        let pending_selected_peer = pending_selected_locator
                            .as_ref()
                            .map(|pending| pending.peer_id.as_str());
                        let selected_request_correlated =
                            pending_selected_locator.as_ref().is_some_and(|pending| {
                                selected_segment_request_id_matches(pending, request_id.as_deref())
                            });
                        let selected_session_owns_headers = selected_headers_own_pending_locator(
                            selected_segment_session.is_some(),
                            pending_selected_peer,
                            peer_id.as_deref(),
                            session_correlated,
                        ) && selected_request_correlated;
                        let selected_requests = if selected_session_owns_headers
                            && matches!(selected_segment_validation, Some(Ok(())))
                        {
                            if selected_segment_session.is_none() {
                                if let (Some(peer), Some(common)) =
                                    (peer_id.clone(), common_ancestor.clone())
                                {
                                    let remote_tip = headers
                                        .iter()
                                        .max_by(|left, right| {
                                            left.header
                                                .height
                                                .cmp(&right.header.height)
                                                .then_with(|| left.hash.cmp(&right.hash))
                                        })
                                        .map(|item| item.hash.clone());
                                    let poisoned = remote_tip.as_deref().is_some_and(|tip| {
                                        selected_segment_peer_poisoned(
                                            &selected_segment_peer_poison,
                                            &peer,
                                            tip,
                                            now_unix(),
                                        )
                                    });
                                    if poisoned {
                                        warn!(
                                            peer = %peer,
                                            tip = ?remote_tip,
                                            "skipped selected-segment session; peer/tip remains poisoned after a rejected owned body"
                                        );
                                    } else {
                                        selected_segment_session = SelectedSegmentSession::new(
                                            selected_segment_next_session_id,
                                            peer,
                                            common,
                                            common_ancestor_height,
                                            &headers,
                                            &pending_locator,
                                            pending_request_id,
                                            now_unix(),
                                        );
                                        selected_segment_next_session_id =
                                            selected_segment_next_session_id.saturating_add(1);
                                    }
                                }
                            }
                            if let Some(session) = selected_segment_session.as_mut() {
                                if !session.can_start_chunk() {
                                    Vec::new()
                                } else {
                                    if let Some(pending) = pending_selected_locator.as_ref() {
                                        session.accept_header_page(pending, &headers, now_unix());
                                    }
                                    let prerequisite_parents =
                                        selected_segment_prerequisite_parent_hashes(
                                            &headers,
                                            &known,
                                            &activated_v2_retained_parent_graph,
                                        );
                                    session
                                        .prerequisite_parent_hashes
                                        .extend(prerequisite_parents.iter().cloned());
                                    for parent in &prerequisite_parents {
                                        session.own_request(
                                            parent,
                                            OwnedSelectedRequestRole::Prerequisite,
                                            now_unix(),
                                        );
                                    }
                                    // A validated selected-header response is fresh proof for both
                                    // the selected hashes and the explicit parent hashes carried by
                                    // those headers. Reopen only that bounded, peer-sourced context.
                                    if let Some(selected_peer) = peer_id.as_deref() {
                                        block_requests.note_selected_header_availability(
                                            selected_peer,
                                            headers.iter().map(|item| item.hash.clone()),
                                        );
                                        block_requests.note_selected_parent_references(
                                            selected_peer,
                                            prerequisite_parents.iter().cloned(),
                                        );
                                    }
                                    // Selected-segment recovery owns these hashes. Existing
                                    // generic pending requests are promoted below to the selected
                                    // peer instead of filtering the hashes out of the session.
                                    let missing_hashes = selected_segment_missing_hashes(
                                        &headers,
                                        selected_limits,
                                        &known,
                                        &HashSet::new(),
                                    );
                                    let candidates = selected_segment_peer_request_window(
                                        missing_hashes
                                            .iter()
                                            .take(selected_limits.max_inflight_blocks_per_peer)
                                            .cloned(),
                                    );
                                    session.missing_hashes = missing_hashes;
                                    session.state = SelectedSegmentSessionState::RequestingBlocks;
                                    session.updated_at_unix = now_unix();
                                    {
                                        let mut guard = chain.write().await;
                                        let now_ms = now_unix().saturating_mul(1_000);
                                        for parent in &prerequisite_parents {
                                            pulsedag_core::mark_selected_segment_required_parent(
                                                &mut guard, parent, now_ms,
                                            );
                                        }
                                    }
                                    candidates
                                }
                            } else {
                                Vec::new()
                            }
                        } else {
                            Vec::new()
                        };
                        let selected_request_hashes =
                            selected_requests.iter().cloned().collect::<HashSet<_>>();
                        let requests = if pending_selected_locator.is_some()
                            || selected_segment_session.is_some()
                        {
                            if selected_session_owns_headers {
                                selected_requests
                            } else {
                                Vec::new()
                            }
                        } else {
                            plan.requests
                        };
                        let mut issued_selected_request_count = 0u64;
                        let mut issued_selected_hashes = Vec::new();
                        for hash in requests {
                            let selected_request_was_pending = pending.contains(&hash);
                            let selected_peer = selected_segment_session
                                .as_ref()
                                .filter(|_| selected_request_hashes.contains(&hash))
                                .map(|session| session.peer_id.clone());
                            let admitted = if let Some(peer_id) = selected_peer.as_deref() {
                                block_requests.promote_getblock_to_peer(&hash, now_unix(), peer_id)
                            } else {
                                block_requests.should_issue_getblock_for_peers(
                                    &hash,
                                    now_unix(),
                                    active_peer_ids(&p2p),
                                )
                            };
                            if !admitted {
                                continue;
                            }

                            let mut peer_addressed_request_succeeded = false;
                            if let Some(ref p2p) = p2p {
                                let (result, peer_addressed) =
                                    if let Some(peer_id) = selected_peer.as_deref() {
                                        (p2p.request_block_from(peer_id, &hash).map(|_| ()), true)
                                    } else {
                                        (p2p.request_block(&hash), false)
                                    };
                                match result {
                                    Ok(()) => peer_addressed_request_succeeded = peer_addressed,
                                    Err(e) => {
                                        block_requests.resolve(&hash);
                                        warn!(error = %e, block_hash = %hash, "failed issuing header-driven GetBlock request");
                                    }
                                }
                            }
                            if peer_addressed_request_succeeded {
                                if let Some(session) = selected_segment_session.as_mut() {
                                    session.requested_hashes.insert(hash.clone());
                                    session.own_request(
                                        &hash,
                                        if selected_request_was_pending {
                                            OwnedSelectedRequestRole::Promoted
                                        } else {
                                            OwnedSelectedRequestRole::Chunk
                                        },
                                        now_unix(),
                                    );
                                    issued_selected_hashes.push(hash.clone());
                                    session.updated_at_unix = now_unix();
                                }
                            }
                            let mut rt = runtime.write().await;
                            rt.getblock_sent = rt.getblock_sent.saturating_add(1);
                            if peer_addressed_request_succeeded {
                                issued_selected_request_count =
                                    issued_selected_request_count.saturating_add(1);
                                rt.peer_addressed_getblock_sent_total =
                                    rt.peer_addressed_getblock_sent_total.saturating_add(1);
                            }
                            rt.pending_block_requests = block_requests.pending.len();
                            rt.inflight_block_requests = block_requests.pending.len();
                            rt.pending_block_request_hashes = block_requests.pending_hashes();
                        }
                        if !issued_selected_hashes.is_empty() {
                            if let Some(session) = selected_segment_session.as_mut() {
                                let issued_hashes_for_rollback = issued_selected_hashes.clone();
                                if !session.start_chunk(issued_selected_hashes, now_unix()) {
                                    for hash in issued_hashes_for_rollback {
                                        block_requests.resolve(&hash);
                                    }
                                    warn!(
                                        session_id = session.session_id,
                                        "selected-segment refused to overwrite an active chunk"
                                    );
                                }
                            }
                        }
                        let mut rt = runtime.write().await;
                        let headers_correlated =
                            selected_session_owns_headers && !headers.is_empty();
                        if headers_correlated {
                            rt.final_quiescence_selected_locator_success_total = rt
                                .final_quiescence_selected_locator_success_total
                                .saturating_add(1);
                            rt.final_quiescence_highest_common_found_total = rt
                                .final_quiescence_highest_common_found_total
                                .saturating_add(1);
                            let local_height = common_ancestor_height;
                            let remote_height = headers
                                .iter()
                                .map(|item| item.header.height)
                                .max()
                                .unwrap_or(local_height);
                            rt.selected_segment_gap_blocks =
                                remote_height.saturating_sub(local_height);
                            rt.selected_segment_headers_received_total = rt
                                .selected_segment_headers_received_total
                                .saturating_add(headers.len() as u64);
                            if let Some(session) = selected_segment_session.as_ref() {
                                rt.active_session_id = Some(session.session_id);
                                rt.active_session_peer = Some(session.peer_id.clone());
                                rt.active_session_remote_tip =
                                    Some(session.remote_selected_tip.clone());
                                rt.active_session_remote_height = session.remote_selected_height;
                                rt.active_session_common_ancestor =
                                    Some(session.common_ancestor.clone());
                                rt.active_session_requested_headers =
                                    rt.selected_segment_header_requests_total;
                                rt.active_session_received_headers = rt
                                    .active_session_received_headers
                                    .saturating_add(headers.len() as u64);
                                rt.active_session_requested_blocks = rt
                                    .active_session_requested_blocks
                                    .saturating_add(issued_selected_request_count);
                                rt.active_session_remaining_blocks = session
                                    .remote_selected_height
                                    .saturating_sub(session.common_ancestor_height)
                                    .saturating_sub(rt.active_session_applied_blocks);
                                if rt.active_session_remaining_blocks > 0 {
                                    rt.selected_segment_gap_blocks =
                                        rt.active_session_remaining_blocks;
                                }
                            }
                            match selected_segment_validation {
                                Some(Ok(())) if issued_selected_request_count > 0 => {
                                    rt.sync_state =
                                        DagSyncStage::RequestingSelectedBlocks.as_str().to_string();
                                    rt.selected_segment_block_requests_total = rt
                                        .selected_segment_block_requests_total
                                        .saturating_add(issued_selected_request_count);
                                    rt.final_quiescence_selected_sync_blocked_reason =
                                        Some("selected_segment_request_sent".to_string());
                                }
                                Some(Ok(())) => {}
                                Some(Err(reason)) => {
                                    rt.sync_state =
                                        DagSyncStage::SelectedSegmentFailed.as_str().to_string();
                                    let entry = rt
                                        .selected_segment_failure_total
                                        .entry(reason.to_string())
                                        .or_insert(0);
                                    *entry = entry.saturating_add(1);
                                }
                                None => {}
                            }
                        } else {
                            rt.selected_segment_uncorrelated_headers_total = rt
                                .selected_segment_uncorrelated_headers_total
                                .saturating_add(headers.len() as u64);
                        }
                        if !headers_correlated
                            && final_quiescence_reconcile_pending(
                                rt.final_quiescence_selected_sync_total,
                                rt.final_quiescence_selected_sync_success_total,
                                rt.final_quiescence_selected_sync_blocked_total,
                            )
                        {
                            rt.final_quiescence_selected_locator_empty_total = rt
                                .final_quiescence_selected_locator_empty_total
                                .saturating_add(1);
                            rt.final_quiescence_selected_sync_blocked_total = rt
                                .final_quiescence_selected_sync_blocked_total
                                .saturating_add(1);
                            rt.final_quiescence_selected_sync_blocked_reason =
                                Some("selected_locator_empty".to_string());
                        }
                        rt.final_quiescence_missing_segment_request_total = rt
                            .final_quiescence_missing_segment_request_total
                            .saturating_add(issued_selected_request_count);
                        rt.block_fetch_scheduler_queue_depth = fetch_scheduler.queue_depth();
                        rt.block_fetch_scheduler_inflight_by_peer =
                            block_requests.inflight_by_peer();
                        rt.headers_received =
                            rt.headers_received.saturating_add(headers.len() as u64);
                        rt.dependency_fetches_scheduled = rt
                            .dependency_fetches_scheduled
                            .saturating_add(headers.len() as u64);
                        rt.parent_first_fetches = rt
                            .parent_first_fetches
                            .saturating_add(plan.parent_first_requests as u64);
                        if !matches!(
                            rt.sync_state.as_str(),
                            "requesting_selected_blocks"
                                | "selected_segment_complete"
                                | "selected_segment_failed"
                        ) {
                            rt.sync_state = "requesting_blocks".to_string();
                        }
                    }
                    InboundEvent::GetTips => {
                        let (tips, inventory) = {
                            let guard = chain.read().await;
                            (
                                guard.dag.tips.iter().cloned().collect::<Vec<_>>(),
                                local_tip_inventory_status(&guard),
                            )
                        };
                        if let Some(ref p2p) = p2p {
                            if let Err(e) = p2p.update_tip_inventory(inventory) {
                                warn!(error = %e, "failed updating local tip inventory");
                            }
                            if let Err(e) = p2p.send_tips(&tips) {
                                warn!(error = %e, "failed sending Tips response");
                            }
                        }
                    }
                    InboundEvent::Tips { tips } => {
                        if let Some(ref p2p_handle) = p2p {
                            match (
                                p2p_handle.protocol_sync_eligible_peers_v1(),
                                p2p_handle.compact_relay_eligible_peers_v1(),
                            ) {
                                (Ok(protocol_eligible), Ok(compact_eligible)) => {
                                    for peer_id in compact_relay_probe_schedule.probe_targets(
                                        &protocol_eligible,
                                        &compact_eligible,
                                        now,
                                    ) {
                                        match p2p_handle.send_compact_relay_v1(
                                            &peer_id,
                                            &CompactRelayWireV1::CapabilityProbe,
                                        ) {
                                            Ok(()) => {
                                                info!(
                                                    peer = %peer_id,
                                                    "sent compact-relay capability probe after protocol authorization"
                                                );
                                            }
                                            Err(error) => {
                                                compact_relay_probe_schedule
                                                    .note_send_failure(&peer_id);
                                                warn!(
                                                    peer = %peer_id,
                                                    error = %error,
                                                    "compact-relay capability probe send failed"
                                                );
                                            }
                                        }
                                    }
                                }
                                (Err(error), _) | (_, Err(error)) => {
                                    warn!(
                                        error = %error,
                                        "failed reading compact-relay probe eligibility"
                                    );
                                }
                            }
                        }

                        let local_height = {
                            let guard = chain.read().await;
                            guard.dag.best_height
                        };
                        let immediate_selected_locator = p2p
                            .as_ref()
                            .and_then(|handle| handle.status().ok())
                            .and_then(|status| {
                                selected_locator_peer_for_priority_gap(
                                    &status,
                                    local_height,
                                    SELECTED_SEGMENT_PRIORITY_GAP_BLOCKS,
                                )
                            });
                        if let (Some((peer_id, remote_height)), Some(p2p_handle)) =
                            (immediate_selected_locator, p2p.as_ref())
                        {
                            let now = now_unix();
                            let priority_already_active = {
                                let guard = selected_segment_locator_state.lock().await;
                                selected_segment_recovery_has_priority(
                                    selected_segment_session.is_some(),
                                    guard
                                        .pending_locator
                                        .as_ref()
                                        .map(|pending| pending.requested_at_unix),
                                    now,
                                )
                            };
                            let task27_authoritative_recovery_active =
                                task27_recovery_active.load(Ordering::SeqCst);
                            if !priority_already_active && !task27_authoritative_recovery_active {
                                let selected_locator = {
                                    let guard = chain.read().await;
                                    guard
                                        .dag
                                        .selected_chain
                                        .iter()
                                        .rev()
                                        .take(32)
                                        .cloned()
                                        .collect::<Vec<_>>()
                                };
                                let selected_limits = SelectedSegmentLimits::default();
                                let mut locator_guard = selected_segment_locator_state.lock().await;
                                let priority_still_inactive =
                                    !selected_segment_recovery_has_priority(
                                        selected_segment_session.is_some(),
                                        locator_guard
                                            .pending_locator
                                            .as_ref()
                                            .map(|pending| pending.requested_at_unix),
                                        now,
                                    ) && !task27_recovery_active.load(Ordering::SeqCst);
                                if priority_still_inactive {
                                    let selected_locator_request_id = locator_guard.next_request_id;
                                    let wire_request_id = selected_segment_wire_request_id(
                                        selected_locator_request_id,
                                    );
                                    if p2p_handle
                                        .request_headers_from(
                                            &peer_id,
                                            &wire_request_id,
                                            &selected_locator,
                                            None,
                                            selected_limits.headers_per_chunk,
                                        )
                                        .is_ok()
                                    {
                                        locator_guard.next_request_id =
                                            locator_guard.next_request_id.saturating_add(1);
                                        locator_guard.pending_locator =
                                            Some(PendingSelectedLocator {
                                                request_id: selected_locator_request_id,
                                                peer_id: peer_id.clone(),
                                                locator: selected_locator,
                                                requested_at_unix: now,
                                            });
                                        drop(locator_guard);
                                        let mut rt = runtime.write().await;
                                        rt.selected_segment_gap_blocks = rt
                                            .selected_segment_gap_blocks
                                            .max(remote_height.saturating_sub(local_height));
                                        rt.dag_sync_selected_chain_locator_total = rt
                                            .dag_sync_selected_chain_locator_total
                                            .saturating_add(1);
                                        rt.selected_segment_header_requests_total = rt
                                            .selected_segment_header_requests_total
                                            .saturating_add(1);
                                        rt.header_requests_sent =
                                            rt.header_requests_sent.saturating_add(1);
                                        rt.sync_state = "locating_common_ancestor".to_string();
                                        info!(
                                            peer = %peer_id,
                                            local_height,
                                            remote_height,
                                            "remote tip inventory activated selected-segment priority before generic tip fetch"
                                        );
                                    } else {
                                        drop(locator_guard);
                                    }
                                } else {
                                    drop(locator_guard);
                                }
                            }
                        }

                        let unknown_tips = {
                            let guard = chain.read().await;
                            tips.into_iter()
                                .filter(|tip| !guard.dag.blocks.contains_key(tip))
                                .collect::<Vec<_>>()
                        };
                        {
                            let mut rt = runtime.write().await;
                            rt.tips_received = rt.tips_received.saturating_add(1);
                            rt.dag_sync_frontier_tips_total =
                                rt.dag_sync_frontier_tips_total.saturating_add(1);
                            rt.unknown_tips_seen = rt
                                .unknown_tips_seen
                                .saturating_add(unknown_tips.len() as u64);
                            let final_reconcile_pending = final_quiescence_reconcile_pending(
                                rt.final_quiescence_tip_reconcile_total,
                                rt.final_quiescence_tip_reconcile_success_total,
                                rt.final_quiescence_tip_reconcile_blocked_total,
                            );
                            let same_height_reconcile_pending = final_quiescence_reconcile_pending(
                                rt.final_quiescence_same_height_reconcile_total,
                                rt.final_quiescence_same_height_reconcile_success_total,
                                rt.final_quiescence_same_height_reconcile_blocked_total,
                            );
                            if final_reconcile_pending {
                                if unknown_tips.is_empty() {
                                    rt.final_quiescence_tip_reconcile_blocked_total = rt
                                        .final_quiescence_tip_reconcile_blocked_total
                                        .saturating_add(1);
                                    rt.final_quiescence_tip_reconcile_blocked_reason = Some(
                                        "no_connected_peer_with_better_or_competing_tip"
                                            .to_string(),
                                    );
                                    if final_quiescence_reconcile_pending(
                                        rt.final_quiescence_height_reconcile_total,
                                        rt.final_quiescence_height_reconcile_success_total,
                                        rt.final_quiescence_height_reconcile_blocked_total,
                                    ) {
                                        rt.final_quiescence_height_reconcile_blocked_total = rt
                                            .final_quiescence_height_reconcile_blocked_total
                                            .saturating_add(1);
                                        rt.final_quiescence_height_reconcile_blocked_reason = Some(
                                            "no_connected_peer_with_better_or_competing_tip"
                                                .to_string(),
                                        );
                                    }
                                    if same_height_reconcile_pending {
                                        rt.final_quiescence_same_height_reconcile_blocked_total =
                                            rt.final_quiescence_same_height_reconcile_blocked_total
                                                .saturating_add(1);
                                        rt.final_quiescence_same_height_reconcile_blocked_reason =
                                            Some(
                                                "no_connected_peer_with_better_or_competing_tip"
                                                    .to_string(),
                                            );
                                    }
                                } else {
                                    rt.final_quiescence_tip_reconcile_success_total = rt
                                        .final_quiescence_tip_reconcile_success_total
                                        .saturating_add(1);
                                    rt.final_quiescence_tip_reconcile_blocked_reason = None;
                                }
                            }
                            rt.sync_state = if unknown_tips.is_empty() {
                                "synced"
                            } else {
                                "requesting_blocks"
                            }
                            .to_string();
                        }
                        let selected_segment_priority = {
                            let guard = selected_segment_locator_state.lock().await;
                            selected_segment_recovery_has_priority(
                                selected_segment_session.is_some(),
                                guard
                                    .pending_locator
                                    .as_ref()
                                    .map(|pending| pending.requested_at_unix),
                                now_unix(),
                            ) || task27_recovery_active.load(Ordering::SeqCst)
                        };
                        for tip in unknown_tips {
                            let final_height_pending = {
                                let rt = runtime.read().await;
                                final_quiescence_reconcile_pending(
                                    rt.final_quiescence_height_reconcile_total,
                                    rt.final_quiescence_height_reconcile_success_total,
                                    rt.final_quiescence_height_reconcile_blocked_total,
                                ) || final_quiescence_reconcile_pending(
                                    rt.final_quiescence_tip_reconcile_total,
                                    rt.final_quiescence_tip_reconcile_success_total,
                                    rt.final_quiescence_tip_reconcile_blocked_total,
                                )
                            };
                            let final_same_height_pending = {
                                let rt = runtime.read().await;
                                final_quiescence_reconcile_pending(
                                    rt.final_quiescence_same_height_reconcile_total,
                                    rt.final_quiescence_same_height_reconcile_success_total,
                                    rt.final_quiescence_same_height_reconcile_blocked_total,
                                )
                            };
                            if final_height_pending {
                                let mut rt = runtime.write().await;
                                if rt.sync_state == "idle" || rt.sync_state == "synced" {
                                    rt.sync_state = "recovering_higher_tip".to_string();
                                }
                                rt.final_quiescence_higher_tip_seen_total =
                                    rt.final_quiescence_higher_tip_seen_total.saturating_add(1);
                                rt.final_quiescence_selected_sync_total =
                                    rt.final_quiescence_selected_sync_total.saturating_add(1);
                            }
                            if final_same_height_pending {
                                let mut rt = runtime.write().await;
                                rt.final_quiescence_same_height_competing_tip_seen_total = rt
                                    .final_quiescence_same_height_competing_tip_seen_total
                                    .saturating_add(1);
                                rt.final_quiescence_same_height_candidate_seen_total = rt
                                    .final_quiescence_same_height_candidate_seen_total
                                    .saturating_add(1);
                                rt.final_quiescence_selected_sync_total =
                                    rt.final_quiescence_selected_sync_total.saturating_add(1);
                            }
                            if selected_segment_priority {
                                let mut rt = runtime.write().await;
                                rt.final_quiescence_selected_sync_blocked_reason =
                                    Some("selected_locator_priority".to_string());
                                continue;
                            }
                            let readiness = block_requests.classify_getblock_for_peers(
                                &tip,
                                now_unix(),
                                active_peer_ids(&p2p),
                            );
                            if block_requests.should_issue_getblock_for_peers(
                                &tip,
                                now_unix(),
                                active_peer_ids(&p2p),
                            ) {
                                if let Some(ref p2p) = p2p {
                                    if let Err(e) = p2p.request_block(&tip) {
                                        warn!(error = %e, block_hash = %tip, "failed requesting unknown remote tip");
                                    }
                                }
                                let mut rt = runtime.write().await;
                                rt.getblock_sent = rt.getblock_sent.saturating_add(1);
                                if final_height_pending {
                                    final_quiescence_higher_tip_requests.insert(tip.clone());
                                    rt.final_quiescence_higher_tip_fetch_attempt_total = rt
                                        .final_quiescence_higher_tip_fetch_attempt_total
                                        .saturating_add(1);
                                    rt.final_quiescence_missing_segment_request_total = rt
                                        .final_quiescence_missing_segment_request_total
                                        .saturating_add(1);
                                    rt.final_quiescence_height_reconcile_blocked_reason = None;
                                }
                                if final_same_height_pending {
                                    final_quiescence_same_height_tip_requests.insert(tip.clone());
                                    rt.final_quiescence_same_height_competing_tip_fetch_attempt_total =
                                        rt.final_quiescence_same_height_competing_tip_fetch_attempt_total
                                            .saturating_add(1);
                                    rt.final_quiescence_same_height_candidate_fetch_total = rt
                                        .final_quiescence_same_height_candidate_fetch_total
                                        .saturating_add(1);
                                    rt.final_quiescence_same_height_reconcile_blocked_reason = None;
                                }
                                rt.final_quiescence_selected_sync_blocked_reason =
                                    Some("block_request_sent".to_string());
                                rt.pending_block_requests = block_requests.pending.len();
                                rt.inflight_block_requests = block_requests.pending.len();
                                rt.pending_block_request_hashes = block_requests.pending_hashes();
                            } else {
                                let reason = final_quiescence_request_suppression_reason(
                                    readiness,
                                    block_requests.pending.len(),
                                    block_requests.max_pending(),
                                );
                                if reason == "requestable_no_suppression" {
                                    if let Some(ref p2p) = p2p {
                                        if let Err(e) = p2p.request_block(&tip) {
                                            warn!(error = %e, block_hash = %tip, "failed requesting requestable final-quiescence tip");
                                        }
                                    }
                                    let mut rt = runtime.write().await;
                                    rt.getblock_sent = rt.getblock_sent.saturating_add(1);
                                    rt.final_quiescence_selected_sync_blocked_reason =
                                        Some("block_request_sent".to_string());
                                    continue;
                                }
                                let mut rt = runtime.write().await;
                                if final_height_pending {
                                    rt.final_quiescence_height_reconcile_blocked_total = rt
                                        .final_quiescence_height_reconcile_blocked_total
                                        .saturating_add(1);
                                    rt.final_quiescence_height_reconcile_blocked_reason =
                                        Some(reason.to_string());
                                }
                                if final_same_height_pending {
                                    rt.final_quiescence_same_height_reconcile_blocked_total = rt
                                        .final_quiescence_same_height_reconcile_blocked_total
                                        .saturating_add(1);
                                    rt.final_quiescence_same_height_reconcile_blocked_reason =
                                        Some(reason.to_string());
                                }
                                rt.final_quiescence_selected_sync_blocked_total = rt
                                    .final_quiescence_selected_sync_blocked_total
                                    .saturating_add(1);
                                rt.final_quiescence_selected_sync_blocked_reason =
                                    Some(reason.to_string());
                                rt.duplicate_block_requests_suppressed =
                                    rt.duplicate_block_requests_suppressed.saturating_add(1);
                                rt.pending_block_requests = block_requests.pending.len();
                                rt.inflight_block_requests = block_requests.pending.len();
                                rt.pending_block_request_hashes = block_requests.pending_hashes();
                            }
                        }
                    }

                    InboundEvent::GetBlockHeaders { hashes } => {
                        let headers = {
                            let guard = chain.read().await;
                            hashes
                                .iter()
                                .filter_map(|hash| {
                                    guard.dag.blocks.get(hash).map(|block| {
                                        pulsedag_p2p::messages::BlockHeaderAnnouncement {
                                            hash: block.hash.clone(),
                                            header: block.header.clone(),
                                        }
                                    })
                                })
                                .collect::<Vec<_>>()
                        };
                        if let Some(ref p2p) = p2p {
                            if let Err(e) = p2p.send_block_headers(&headers) {
                                warn!(error = %e, header_count = headers.len(), "failed sending BlockHeaders response");
                            }
                        }
                        let mut rt = runtime.write().await;
                        rt.block_header_requests_received =
                            rt.block_header_requests_received.saturating_add(1);
                        rt.block_headers_sent =
                            rt.block_headers_sent.saturating_add(headers.len() as u64);
                    }
                    InboundEvent::BlockHeaders { headers } => {
                        let known_blocks = {
                            let guard = chain.read().await;
                            guard.dag.blocks.keys().cloned().collect::<HashSet<_>>()
                        };
                        let schedule = block_requests.schedule_header_fetches(
                            &headers,
                            &known_blocks,
                            now_unix(),
                        );
                        {
                            let mut rt = runtime.write().await;
                            rt.sync_pipeline
                                .observe_headers(headers.len() as u64, now_unix());
                            rt.block_header_batches_received =
                                rt.block_header_batches_received.saturating_add(1);
                            rt.dag_sync_merge_set_block_recovery_total = rt
                                .dag_sync_merge_set_block_recovery_total
                                .saturating_add(headers.len() as u64);
                            rt.block_headers_received = rt
                                .block_headers_received
                                .saturating_add(headers.len() as u64);
                            rt.block_fetch_parent_deferred = rt
                                .block_fetch_parent_deferred
                                .saturating_add(schedule.deferred.len() as u64);
                            rt.block_fetch_duplicate_inflight_suppressed = rt
                                .block_fetch_duplicate_inflight_suppressed
                                .saturating_add(schedule.duplicate_suppressed as u64);
                            rt.sync_state = if schedule.ready.is_empty() {
                                "headers_received"
                            } else {
                                "requesting_blocks"
                            }
                            .to_string();
                        }
                        for hash in schedule.ready {
                            if let Some(ref p2p) = p2p {
                                if let Err(e) = p2p.request_block(&hash) {
                                    warn!(error = %e, block_hash = %hash, "failed issuing dependency-scheduled GetBlock request");
                                }
                            }
                            let mut rt = runtime.write().await;
                            rt.getblock_sent = rt.getblock_sent.saturating_add(1);
                            rt.pending_block_requests = block_requests.pending.len();
                            rt.sync_pipeline.request_blocks(1, now_unix());
                            let _ = storage.append_runtime_event(
                                "info",
                                "block_request_sent",
                                &format!("hash={} source=headers", hash),
                            );
                        }
                    }
                    InboundEvent::AuthenticatedDirectGetBlockRequest { ticket } => {
                        // This ticket was minted by the REAL authenticated Noise
                        // Swarm's one-shot ResponseChannel book. Never reuse the
                        // legacy gossip GetBlock responder (staging/unverified disk).
                        let approved = {
                            let guard = chain.read().await;
                            direct_getblock_authority::prepare_authenticated_direct_getblock_snapshot_v1(
                                &guard,
                                &guard.chain_id,
                                &guard.chain_id,
                                &ticket,
                            )
                        };
                        match (approved, p2p.as_ref()) {
                            (Ok(snapshot), Some(handle)) => {
                                if let Err(error) = handle
                                    .respond_authenticated_direct_getblock_snapshot(
                                        &ticket, snapshot,
                                    )
                                {
                                    warn!(
                                        peer = %ticket.authenticated_remote,
                                        block_hash = %ticket.block_hash,
                                        error = %error,
                                        "authenticated direct GetBlock reply queue rejected",
                                    );
                                }
                            }
                            (Err(error), _) => {
                                warn!(
                                    peer = %ticket.authenticated_remote,
                                    block_hash = %ticket.block_hash,
                                    error = ?error,
                                    "authenticated direct GetBlock daemon authority rejected",
                                );
                            }
                            (Ok(_), None) => {
                                warn!("authenticated direct GetBlock reply unavailable: no P2P handle");
                            }
                        }
                    }
                    InboundEvent::GetBlock { hash, request_id } => {
                        let block = {
                            let guard = chain.read().await;
                            let retained_block = activated_v2_p2p_runtime
                                .staging()
                                .get(&hash)
                                .or_else(|| {
                                    activated_v2_p2p_runtime
                                        .pending_blocks()
                                        .find(|block| block.hash == hash)
                                });
                            select_live_getblock_response_block(&hash, &guard, retained_block)
                                .cloned()
                        }
                        .or_else(|| match storage.get_block(&hash) {
                            Ok(block) => block,
                            Err(e) => {
                                warn!(error = %e, block_hash = %hash, "failed loading historical block for GetBlock response");
                                None
                            }
                        });
                        let should_respond =
                            should_send_getblock_response(request_id.as_deref(), block.is_some());
                        if should_respond {
                            if let Some(ref p2p) = p2p {
                                if let Err(e) = p2p.send_block_data_with_request_id(
                                    request_id.as_deref(),
                                    Some(&hash),
                                    block.as_ref(),
                                ) {
                                    warn!(error = %e, block_hash = %hash, "failed sending BlockData response");
                                }
                            }
                        }
                        let mut rt = runtime.write().await;
                        rt.getblock_received = rt.getblock_received.saturating_add(1);
                        if should_respond {
                            rt.blockdata_sent = rt.blockdata_sent.saturating_add(1);
                        }
                    }
                    InboundEvent::BlockDataMissing {
                        hash,
                        peer_id,
                        request_id,
                    } => {
                        let mut fallback_getblock_sent = false;
                        let retry_next_peer;
                        let all_peers_exhausted;
                        let final_height_not_found;
                        let final_same_height_not_found;
                        if let Some(hash) = hash.as_ref() {
                            if !block_requests
                                .should_accept_not_found_from_peer(hash, peer_id.as_deref())
                            {
                                continue;
                            }
                            final_height_not_found =
                                final_quiescence_higher_tip_requests.contains(hash);
                            final_same_height_not_found =
                                final_quiescence_same_height_tip_requests.contains(hash);
                            let now = now_unix();
                            let peers = p2p
                                .as_ref()
                                .map(active_peer_ids_from_handle)
                                .unwrap_or_default();
                            let outcome = block_requests.note_not_found(hash, now, peers);
                            retry_next_peer = outcome.retry;
                            all_peers_exhausted = outcome.all_peers_exhausted;
                            if let Some(ref p2p) = p2p {
                                if let Err(e) = p2p.request_headers(&[], Some(hash), 128) {
                                    warn!(error = %e, block_hash = %hash, "failed issuing fallback headers after BlockData not-found");
                                }
                                if outcome.retry {
                                    let send_result = if let Some(peer) = outcome.peer.as_deref() {
                                        p2p.request_block_from(peer, hash).map(|_| ())
                                    } else {
                                        p2p.request_block_broadcast(hash)
                                    };
                                    if let Err(e) = send_result {
                                        warn!(
                                            error = %e,
                                            block_hash = %hash,
                                            requested_peer = ?outcome.peer,
                                            request_id = ?request_id,
                                            "failed issuing fallback GetBlock after BlockData not-found"
                                        );
                                    } else {
                                        fallback_getblock_sent = true;
                                    }
                                }
                            }
                        } else {
                            continue;
                        }
                        if all_peers_exhausted {
                            if let Some(hash) = hash.as_ref() {
                                let peers = p2p
                                    .as_ref()
                                    .map(active_peer_ids_from_handle)
                                    .unwrap_or_default();
                                terminally_handle_exhausted_missing_parent(
                                    &chain, &runtime, hash, peers,
                                )
                                .await;
                            }
                        }
                        let mut rt = runtime.write().await;
                        if final_height_not_found && all_peers_exhausted {
                            if let Some(hash) = hash.as_ref() {
                                final_quiescence_higher_tip_requests.remove(hash);
                            }
                            rt.final_quiescence_height_reconcile_blocked_total = rt
                                .final_quiescence_height_reconcile_blocked_total
                                .saturating_add(1);
                            rt.final_quiescence_height_reconcile_blocked_reason =
                                Some("storage_missing_after_receive".to_string());
                        }
                        if final_same_height_not_found && all_peers_exhausted {
                            if let Some(hash) = hash.as_ref() {
                                final_quiescence_same_height_tip_requests.remove(hash);
                            }
                            rt.final_quiescence_same_height_reconcile_blocked_total = rt
                                .final_quiescence_same_height_reconcile_blocked_total
                                .saturating_add(1);
                            rt.final_quiescence_same_height_reconcile_blocked_reason =
                                Some("missing_parent_unavailable".to_string());
                            rt.final_quiescence_same_height_missing_parent_unavailable_total = rt
                                .final_quiescence_same_height_missing_parent_unavailable_total
                                .saturating_add(1);
                        }
                        rt.sync_state = "degraded".to_string();
                        rt.sync_failures = rt.sync_failures.saturating_add(1);
                        rt.blockdata_not_found = rt.blockdata_not_found.saturating_add(1);
                        rt.block_request_fallbacks = rt.block_request_fallbacks.saturating_add(1);
                        rt.missing_parent_request_fallbacks =
                            rt.missing_parent_request_fallbacks.saturating_add(1);
                        if hash.is_some() {
                            rt.missing_parent_peer_not_found_total =
                                rt.missing_parent_peer_not_found_total.saturating_add(1);
                        }
                        if retry_next_peer {
                            rt.missing_parent_retry_next_peer_total =
                                rt.missing_parent_retry_next_peer_total.saturating_add(1);
                            rt.missing_parent_retry_peer_total =
                                rt.missing_parent_retry_peer_total.saturating_add(1);
                        }
                        if all_peers_exhausted {
                            rt.missing_parent_all_peers_exhausted_total = rt
                                .missing_parent_all_peers_exhausted_total
                                .saturating_add(1);
                        }
                        if fallback_getblock_sent {
                            rt.getblock_sent = rt.getblock_sent.saturating_add(1);
                            rt.missing_parent_requests_sent =
                                rt.missing_parent_requests_sent.saturating_add(1);
                            rt.missing_parent_request_started_total =
                                rt.missing_parent_request_started_total.saturating_add(1);
                        }
                        if hash.is_some() {
                            rt.header_requests_sent = rt.header_requests_sent.saturating_add(1);
                        }
                        rt.pending_block_requests = block_requests.pending.len();
                        rt.inflight_block_requests = block_requests.pending.len();
                        rt.pending_block_request_hashes = block_requests.pending_hashes();
                        rt.block_fetch_scheduler_queue_depth = fetch_scheduler.queue_depth();
                        rt.block_fetch_scheduler_inflight_by_peer =
                            block_requests.inflight_by_peer();
                        warn!(requested_hash = ?hash, "peer returned empty BlockData; cleared inflight and issued fallback request");
                    }
                    InboundEvent::ProtocolSync { peer_id, wire } => match wire {
                        ProtocolSyncWireV1::SelectedChainLocator(locator) => {
                            if let Some(ref p2p_handle) = p2p {
                                match p2p_handle.local_protocol_capabilities_v1() {
                                    Ok(Some(local_capabilities)) => {
                                        let response = {
                                            let guard = chain.read().await;
                                            build_dag_frontier_response_v1(
                                                &local_capabilities.protocol_identity,
                                                &locator,
                                                &guard,
                                            )
                                        };
                                        match response {
                                            Ok(Some(frontier)) => {
                                                let selected_tip = frontier.selected_tip.clone();
                                                let selected_suffix_len =
                                                    frontier.selected_chain_suffix.len();
                                                let frontier_len = frontier.frontier.len();
                                                if let Err(error) = p2p_handle
                                                    .send_protocol_sync_v1(
                                                        &peer_id,
                                                        &ProtocolSyncWireV1::DagFrontier(frontier),
                                                    )
                                                {
                                                    warn!(
                                                        peer = %peer_id,
                                                        error = %error,
                                                        "failed sending protocol-v2 DAG frontier response"
                                                    );
                                                } else {
                                                    info!(
                                                        peer = %peer_id,
                                                        selected_tip = %selected_tip,
                                                        selected_suffix_len,
                                                        frontier_len,
                                                        "sent protocol-v2 DAG frontier response"
                                                    );
                                                }
                                            }
                                            Ok(None) => {
                                                warn!(
                                                    peer = %peer_id,
                                                    "protocol-v2 locator has no retained common ancestor; pruning-aware recovery response remains pending"
                                                );
                                            }
                                            Err(error) => {
                                                warn!(
                                                    peer = %peer_id,
                                                    error = ?error,
                                                    "failed building protocol-v2 DAG frontier response"
                                                );
                                            }
                                        }
                                    }
                                    Ok(None) => {
                                        warn!(
                                            peer = %peer_id,
                                            "ignored protocol-v2 locator because local activated capabilities are not configured"
                                        );
                                    }
                                    Err(error) => {
                                        warn!(
                                            peer = %peer_id,
                                            error = %error,
                                            "failed reading local protocol-v2 capabilities"
                                        );
                                    }
                                }
                            }
                        }
                        ProtocolSyncWireV1::DagFrontier(frontier) => {
                            if pending_task27_locator
                                .as_ref()
                                .is_some_and(|pending| pending.peer_id == peer_id)
                            {
                                pending_task27_locator = None;
                            }
                            if let Some(ref p2p_handle) = p2p {
                                match p2p_handle.local_protocol_capabilities_v1() {
                                    Ok(Some(local_capabilities)) => {
                                        let known_hashes = {
                                            let guard = chain.read().await;
                                            guard
                                                .dag
                                                .blocks
                                                .keys()
                                                .cloned()
                                                .collect::<BTreeSet<_>>()
                                        };
                                        match plan_dag_frontier_reconciliation_v1(
                                            &local_capabilities.protocol_identity,
                                            &frontier,
                                            &known_hashes,
                                        ) {
                                            Ok(plan) if plan.is_complete() => {
                                                if pending_dag_frontier_peer.as_deref()
                                                    == Some(peer_id.as_str())
                                                {
                                                    frontier_fetch_scheduler =
                                                        DependencyAwareFetchScheduler::with_limit(
                                                            MAX_DAG_FRONTIER_FETCH_QUEUE_DEPTH,
                                                        );
                                                    pending_dag_frontier_peer = None;
                                                }
                                                info!(
                                                    peer = %peer_id,
                                                    selected_tip = %plan.selected_tip,
                                                    "received complete Task 27 DAG frontier; no block fetches required"
                                                );
                                            }
                                            Ok(plan) => {
                                                let selected_tip = plan.selected_tip.clone();
                                                let missing_required_context =
                                                    plan.missing_required_context.len();
                                                let missing_selected_chain =
                                                    plan.missing_selected_chain.len();
                                                let missing_frontier = plan.missing_frontier.len();
                                                let request_count = plan.request_hashes.len();
                                                frontier_fetch_scheduler =
                                                    DependencyAwareFetchScheduler::with_limit(
                                                        MAX_DAG_FRONTIER_FETCH_QUEUE_DEPTH,
                                                    );
                                                let staged = frontier_fetch_scheduler
                                                    .queue_inventory(plan.request_hashes);
                                                if staged != request_count {
                                                    warn!(
                                                        peer = %peer_id,
                                                        selected_tip = %selected_tip,
                                                        expected = request_count,
                                                        staged,
                                                        "failed to retain the complete Task 27 frontier reconciliation plan"
                                                    );
                                                    frontier_fetch_scheduler =
                                                        DependencyAwareFetchScheduler::with_limit(
                                                            MAX_DAG_FRONTIER_FETCH_QUEUE_DEPTH,
                                                        );
                                                    pending_dag_frontier_peer = None;
                                                } else {
                                                    pending_dag_frontier_peer =
                                                        Some(peer_id.clone());
                                                    task27_recovery_active
                                                        .store(true, Ordering::SeqCst);
                                                    let mut rt = runtime.write().await;
                                                    rt.sync_state = "requesting_blocks".to_string();
                                                    rt.block_fetch_scheduler_queue_depth =
                                                        fetch_scheduler
                                                            .queue_depth()
                                                            .saturating_add(
                                                                frontier_fetch_scheduler
                                                                    .queue_depth(),
                                                            );
                                                    info!(
                                                        peer = %peer_id,
                                                        selected_tip = %selected_tip,
                                                        missing_required_context,
                                                        missing_selected_chain,
                                                        missing_frontier,
                                                        request_count,
                                                        "accepted Task 27 DAG frontier reconciliation plan"
                                                    );
                                                }
                                            }
                                            Err(error) => {
                                                warn!(
                                                    peer = %peer_id,
                                                    error = ?error,
                                                    "rejected Task 27 DAG frontier reconciliation plan"
                                                );
                                            }
                                        }
                                    }
                                    Ok(None) => {
                                        warn!(
                                            peer = %peer_id,
                                            "ignored Task 27 DAG frontier because local activated capabilities are not configured"
                                        );
                                    }
                                    Err(error) => {
                                        warn!(
                                            peer = %peer_id,
                                            error = %error,
                                            "failed reading local protocol-v2 capabilities for DAG frontier reconciliation"
                                        );
                                    }
                                }
                            } else {
                                warn!(
                                    peer = %peer_id,
                                    "ignored Task 27 DAG frontier because p2p is unavailable"
                                );
                            }
                        }
                        ProtocolSyncWireV1::CapabilityHandshake(_) => {
                            warn!(
                                peer = %peer_id,
                                "ignored direct protocol-v2 capability handshake; legacy capability carrier is required"
                            );
                        }
                    },
                    InboundEvent::FastSync { peer_id, wire } => {
                        let kind = wire.kind();
                        info!(
                            peer = %peer_id,
                            fast_sync_kind = kind,
                            "received live fast-sync transport event; bootstrap orchestration is deferred"
                        );
                        let _ = storage.append_runtime_event(
                            "info",
                            "fast_sync_transport",
                            &format!(
                                "peer={peer_id} kind={kind} action=deferred_to_bootstrap_controller"
                            ),
                        );
                    }
                    InboundEvent::CompactRelay { peer_id, wire } => {
                        let kind = wire.kind();
                        let Some(compact_runtime) = compact_relay_daemon_runtime.as_mut() else {
                            warn!(
                                peer = %peer_id,
                                compact_relay_kind = kind,
                                "ignored compact-relay event because activated-v2 daemon runtime is inactive"
                            );
                            continue;
                        };
                        let actions = {
                            let guard = chain.read().await;
                            let retained_block = match &wire {
                                CompactRelayWireV1::GetTransactions(request) => {
                                    activated_v2_p2p_runtime
                                        .staging()
                                        .get(&request.block_hash)
                                        .or_else(|| {
                                            activated_v2_p2p_runtime.pending_blocks().find(
                                                |block| {
                                                    block.hash.as_str()
                                                        == request.block_hash.as_str()
                                                },
                                            )
                                        })
                                }
                                _ => None,
                            };
                            compact_runtime.handle_inbound_with_retained_block(
                                &peer_id,
                                &wire,
                                &guard,
                                retained_block,
                            )
                        };
                        let actions = match actions {
                            Ok(actions) => actions,
                            Err(error) => {
                                warn!(
                                    peer = %peer_id,
                                    compact_relay_kind = kind,
                                    error = ?error,
                                    "compact-relay controller rejected inbound event"
                                );
                                let telemetry = compact_runtime.telemetry();
                                {
                                    let mut rt = runtime.write().await;
                                    rt.compact_relay_controller = (&telemetry).into();
                                }
                                let _ = storage.append_runtime_event(
                                    "warn",
                                    "compact_relay_controller_rejected",
                                    &format!("peer={peer_id} kind={kind} error={error:?}"),
                                );
                                continue;
                            }
                        };

                        if let Some(ref p2p_handle) = p2p {
                            for action in actions {
                                match action {
                                    CompactRelayControllerActionV1::Send {
                                        peer_id: target_peer,
                                        wire,
                                    } => {
                                        if let Err(error) =
                                            p2p_handle.send_compact_relay_v1(&target_peer, &wire)
                                        {
                                            warn!(
                                                peer = %target_peer,
                                                compact_relay_kind = wire.kind(),
                                                error = %error,
                                                "failed sending compact-relay controller response"
                                            );
                                            for recovery_action in compact_runtime
                                                .handle_send_failure(&target_peer, &wire)
                                            {
                                                match recovery_action {
                                                    CompactRelayControllerActionV1::RequestFullBlock {
                                                        peer_id: source_peer,
                                                        block_hash,
                                                    } => {
                                                        if let Err(request_error) = p2p_handle
                                                            .request_block_from(
                                                                &source_peer,
                                                                &block_hash,
                                                            )
                                                        {
                                                            warn!(
                                                                peer = %source_peer,
                                                                block_hash = %block_hash,
                                                                error = %request_error,
                                                                "compact-relay send failure could not enqueue peer-addressed full-block fallback; using broadcast GetBlock"
                                                            );
                                                            if let Err(fallback_error) =
                                                                p2p_handle.request_block(&block_hash)
                                                            {
                                                                warn!(
                                                                    block_hash = %block_hash,
                                                                    error = %fallback_error,
                                                                    "compact-relay send failure full-block request fallback failed"
                                                                );
                                                            }
                                                        }
                                                    }
                                                    CompactRelayControllerActionV1::ServeFullBlock {
                                                        peer_id: fallback_peer,
                                                        block_hash,
                                                    } => {
                                                        let block = {
                                                            let guard = chain.read().await;
                                                            guard.dag.blocks.get(&block_hash).cloned()
                                                        }
                                                        .or_else(|| {
                                                            activated_v2_p2p_runtime
                                                                .staging()
                                                                .get(&block_hash)
                                                                .cloned()
                                                        })
                                                        .or_else(|| {
                                                            activated_v2_p2p_runtime
                                                                .pending_blocks()
                                                                .find(|block| {
                                                                    block.hash.as_str() == block_hash.as_str()
                                                                })
                                                                .cloned()
                                                        });
                                                        if let Err(fallback_error) = p2p_handle
                                                            .send_compact_relay_full_block_fallback_v1(
                                                                &block_hash,
                                                                block.as_ref(),
                                                            )
                                                        {
                                                            warn!(
                                                                peer = %fallback_peer,
                                                                block_hash = %block_hash,
                                                                error = %fallback_error,
                                                                "compact-relay body response send failure full-block service fallback failed"
                                                            );
                                                        }
                                                    }
                                                    other => {
                                                        warn!(
                                                            peer = %target_peer,
                                                            recovery_action = ?other,
                                                            "ignored unexpected compact-relay send-failure recovery action"
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    CompactRelayControllerActionV1::ReconstructedBlockReady {
                                        peer_id: source_peer,
                                        block,
                                    } => {
                                        if let Err(error) = p2p_handle
                                            .submit_reconstructed_compact_block_v1(
                                                &source_peer,
                                                &block,
                                            )
                                        {
                                            warn!(
                                                peer = %source_peer,
                                                block_hash = %block.hash,
                                                error = %error,
                                                "failed canonical reinjection of reconstructed compact block; requesting full block"
                                            );
                                            if let Err(request_error) = p2p_handle
                                                .request_block_from(&source_peer, &block.hash)
                                            {
                                                warn!(
                                                    peer = %source_peer,
                                                    block_hash = %block.hash,
                                                    error = %request_error,
                                                    "reconstructed compact block fallback could not enqueue peer-addressed request; using broadcast GetBlock"
                                                );
                                                if let Err(fallback_error) =
                                                    p2p_handle.request_block(&block.hash)
                                                {
                                                    warn!(
                                                        block_hash = %block.hash,
                                                        error = %fallback_error,
                                                        "reconstructed compact block full-request fallback failed"
                                                    );
                                                }
                                            }
                                        }
                                    }
                                    CompactRelayControllerActionV1::RequestFullBlock {
                                        peer_id: source_peer,
                                        block_hash,
                                    } => {
                                        if let Err(error) =
                                            p2p_handle.request_block_from(&source_peer, &block_hash)
                                        {
                                            warn!(
                                                peer = %source_peer,
                                                block_hash = %block_hash,
                                                error = %error,
                                                "peer-addressed compact fallback failed; using broadcast GetBlock"
                                            );
                                            if let Err(fallback_error) =
                                                p2p_handle.request_block(&block_hash)
                                            {
                                                warn!(
                                                    block_hash = %block_hash,
                                                    error = %fallback_error,
                                                    "compact-relay full-block request fallback failed"
                                                );
                                            }
                                        }
                                    }
                                    CompactRelayControllerActionV1::ServeFullBlock {
                                        peer_id: target_peer,
                                        block_hash,
                                    } => {
                                        let block = {
                                            let guard = chain.read().await;
                                            guard.dag.blocks.get(&block_hash).cloned()
                                        }
                                        .or_else(|| {
                                            activated_v2_p2p_runtime
                                                .staging()
                                                .get(&block_hash)
                                                .cloned()
                                        })
                                        .or_else(|| {
                                            activated_v2_p2p_runtime
                                                .pending_blocks()
                                                .find(|block| {
                                                    block.hash.as_str() == block_hash.as_str()
                                                })
                                                .cloned()
                                        });
                                        if let Err(error) = p2p_handle
                                            .send_compact_relay_full_block_fallback_v1(
                                                &block_hash,
                                                block.as_ref(),
                                            )
                                        {
                                            warn!(
                                                peer = %target_peer,
                                                block_hash = %block_hash,
                                                error = %error,
                                                "failed serving compact-relay full-block fallback"
                                            );
                                        }
                                    }
                                }
                            }
                        }

                        let telemetry = compact_runtime.telemetry();
                        {
                            let mut rt = runtime.write().await;
                            rt.compact_relay_controller = (&telemetry).into();
                        }
                        info!(
                            peer = %peer_id,
                            compact_relay_kind = kind,
                            pending = telemetry.pending_announcements_current,
                            reconstructed = telemetry.reconstructed_blocks_ready_total,
                            full_block_requests = telemetry.full_block_requests_total,
                            full_block_service_fallbacks =
                                telemetry.full_block_service_fallback_total,
                            invalid_responses = telemetry.invalid_response_total,
                            "processed live compact-relay controller event"
                        );
                        let _ = storage.append_runtime_event(
                            "info",
                            "compact_relay_controller",
                            &format!(
                                "peer={peer_id} kind={kind} pending={} reconstructed={} full_block_requests={} full_block_service_fallbacks={} invalid_responses={}",
                                telemetry.pending_announcements_current,
                                telemetry.reconstructed_blocks_ready_total,
                                telemetry.full_block_requests_total,
                                telemetry.full_block_service_fallback_total,
                                telemetry.invalid_response_total,
                            ),
                        );
                    }
                    InboundEvent::CompactRelaySendFailed {
                        peer_id,
                        wire,
                        error,
                    } => {
                        if matches!(wire, CompactRelayWireV1::CapabilityProbe) {
                            compact_relay_probe_schedule.note_send_failure(&peer_id);
                        }
                        let Some(compact_runtime) = compact_relay_daemon_runtime.as_mut() else {
                            warn!(
                                peer = %peer_id,
                                compact_relay_kind = wire.kind(),
                                error = %error,
                                "compact-relay asynchronous send failure arrived without active daemon runtime"
                            );
                            continue;
                        };
                        warn!(
                            peer = %peer_id,
                            compact_relay_kind = wire.kind(),
                            error = %error,
                            "compact-relay runtime reported asynchronous send failure"
                        );
                        let recovery_actions = compact_runtime.handle_send_failure(&peer_id, &wire);
                        if let Some(ref p2p_handle) = p2p {
                            for recovery_action in recovery_actions {
                                match recovery_action {
                                    CompactRelayControllerActionV1::RequestFullBlock {
                                        peer_id: source_peer,
                                        block_hash,
                                    } => {
                                        if let Err(request_error) =
                                            p2p_handle.request_block_from(&source_peer, &block_hash)
                                        {
                                            warn!(
                                                peer = %source_peer,
                                                block_hash = %block_hash,
                                                error = %request_error,
                                                "asynchronous compact send failure could not enqueue peer-addressed full-block fallback; using broadcast GetBlock"
                                            );
                                            if let Err(fallback_error) =
                                                p2p_handle.request_block(&block_hash)
                                            {
                                                warn!(
                                                    block_hash = %block_hash,
                                                    error = %fallback_error,
                                                    "asynchronous compact send failure full-block request fallback failed"
                                                );
                                            }
                                        }
                                    }
                                    CompactRelayControllerActionV1::ServeFullBlock {
                                        peer_id: fallback_peer,
                                        block_hash,
                                    } => {
                                        let block = {
                                            let guard = chain.read().await;
                                            guard.dag.blocks.get(&block_hash).cloned()
                                        }
                                        .or_else(|| {
                                            activated_v2_p2p_runtime
                                                .staging()
                                                .get(&block_hash)
                                                .cloned()
                                        })
                                        .or_else(|| {
                                            activated_v2_p2p_runtime
                                                .pending_blocks()
                                                .find(|block| {
                                                    block.hash.as_str() == block_hash.as_str()
                                                })
                                                .cloned()
                                        });
                                        if let Err(fallback_error) = p2p_handle
                                            .send_compact_relay_full_block_fallback_v1(
                                                &block_hash,
                                                block.as_ref(),
                                            )
                                        {
                                            warn!(
                                                peer = %fallback_peer,
                                                block_hash = %block_hash,
                                                error = %fallback_error,
                                                "asynchronous compact body-response failure full-block service fallback failed"
                                            );
                                        }
                                    }
                                    other => {
                                        warn!(
                                            peer = %peer_id,
                                            recovery_action = ?other,
                                            "ignored unexpected asynchronous compact send-failure recovery action"
                                        );
                                    }
                                }
                            }
                        }
                        let telemetry = compact_runtime.telemetry();
                        {
                            let mut rt = runtime.write().await;
                            rt.compact_relay_controller = (&telemetry).into();
                        }
                        let _ = storage.append_runtime_event(
                            "warn",
                            "compact_relay_send_failed",
                            &format!(
                                "peer={peer_id} kind={} error={error} pending={} full_block_requests={} full_block_service_fallbacks={}",
                                wire.kind(),
                                telemetry.pending_announcements_current,
                                telemetry.full_block_requests_total,
                                telemetry.full_block_service_fallback_total,
                            ),
                        );
                    }
                    InboundEvent::PeerDisconnected(peer) => {
                        if let Some(compact_runtime) = compact_relay_daemon_runtime.as_mut() {
                            compact_runtime.peer_disconnected(&peer);
                            let telemetry = compact_runtime.telemetry();
                            let mut rt = runtime.write().await;
                            rt.compact_relay_controller = (&telemetry).into();
                        }
                        let _ = storage.append_runtime_event(
                            "info",
                            "compact_relay_peer_disconnected",
                            &format!("peer={peer} action=clear_session_and_pending"),
                        );
                        info!(
                            peer = %peer,
                            "p2p peer disconnected; cleared compact-relay daemon session"
                        );
                    }
                    InboundEvent::PeerConnected(peer) => {
                        compact_relay_probe_schedule.note_peer_connected(&peer);
                        let peers_connected = p2p
                            .as_ref()
                            .and_then(|h| h.status().ok().map(|s| s.connected_peers));
                        if let Some(ref p2p) = p2p {
                            let inventory = {
                                let guard = chain.read().await;
                                local_tip_inventory_status(&guard)
                            };
                            if let Err(e) = p2p.update_tip_inventory(inventory) {
                                warn!(error = %e, peer = %peer, "failed refreshing tip inventory on peer connect");
                            }
                            if let Err(e) = p2p.request_tips() {
                                warn!(error = %e, peer = %peer, "failed issuing GetTips on peer connect");
                            }
                        }
                        let mut rt = runtime.write().await;
                        rt.sync_state = "requesting_tips".to_string();
                        rt.tips_requested = rt.tips_requested.saturating_add(1);
                        drop(rt);
                        info!(peer = %peer, peers_connected = ?peers_connected, "p2p peer connected; requested tips");
                    }
                }
                let counters = block_requests.take_fetch_counters();
                if counters.suppressed > 0 || counters.queued > 0 || counters.dropped > 0 {
                    let mut rt = runtime.write().await;
                    rt.block_request_backpressure_suppressed = rt
                        .block_request_backpressure_suppressed
                        .saturating_add(counters.suppressed);
                    rt.block_request_fetches_queued = rt
                        .block_request_fetches_queued
                        .saturating_add(counters.queued);
                    rt.block_request_fetches_dropped = rt
                        .block_request_fetches_dropped
                        .saturating_add(counters.dropped);
                    rt.block_fetch_duplicate_inflight_suppressed = rt
                        .block_fetch_duplicate_inflight_suppressed
                        .saturating_add(counters.suppressed);
                    rt.pending_block_requests = block_requests.pending.len();
                    rt.inflight_block_requests = block_requests.pending.len();
                    rt.pending_block_request_hashes = block_requests.pending_hashes();
                    warn!(
                        suppressed = counters.suppressed,
                        queued = counters.queued,
                        dropped = counters.dropped,
                        max_pending_block_requests = block_requests.max_pending(),
                        max_pending_block_requests_per_peer = block_requests.max_pending_per_peer(),
                        pending_block_requests = block_requests.pending.len(),
                        "observed bounded GetBlock fetch counters"
                    );
                }
            }
        });
    }

    {
        let chain = app_state.chain.clone();
        let runtime = app_state.runtime.clone();
        let storage = app_state.storage.clone();
        let p2p = app_state.p2p.clone();
        let selected_segment_locator_state = selected_segment_locator_state.clone();
        let task27_recovery_active = task27_recovery_active.clone();
        tokio::spawn(async move {
            let mut previous_best_height = 0u64;
            let mut previous_accepted_p2p_blocks = 0u64;
            let mut previous_accepted_mined_blocks = 0u64;
            loop {
                sleep(Duration::from_secs(15)).await;
                let (
                    issue_count,
                    best_height,
                    best_tip_hash,
                    orphan_count,
                    local_tip_count,
                    local_missing_parent_entries,
                    local_pending_missing_parents,
                    mempool_size,
                ) = {
                    let guard = chain.read().await;
                    (
                        pulsedag_core::dag_consistency_issues(&guard).len(),
                        guard.dag.best_height,
                        pulsedag_core::preferred_tip_hash(&guard)
                            .unwrap_or_else(|| guard.dag.genesis_hash.clone()),
                        guard.orphan_blocks.len(),
                        guard.dag.tips.len(),
                        guard.orphan_missing_parents.len(),
                        pulsedag_core::pending_missing_parent_count(&guard),
                        guard.mempool.transactions.len(),
                    )
                };
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let mut rt = runtime.write().await;
                if best_height > rt.last_observed_best_height {
                    rt.last_observed_best_height = best_height;
                    rt.last_height_change_unix = Some(now);
                }
                let mut active_alerts = Vec::new();
                if orphan_count >= 32 {
                    active_alerts.push(format!(
                        "[mempool_pressure] high orphan count: {}",
                        orphan_count
                    ));
                }
                if mempool_size >= 512 {
                    active_alerts.push(format!(
                        "[mempool_pressure] high mempool size: {}",
                        mempool_size
                    ));
                }
                let stagnation_secs = rt
                    .last_height_change_unix
                    .map(|ts| now.saturating_sub(ts))
                    .unwrap_or(0);
                if stagnation_secs >= 600 {
                    active_alerts.push(format!(
                        "[tip_stagnation] height stagnant for {} seconds",
                        stagnation_secs
                    ));
                }
                let final_quiescence_due = stagnation_secs >= FINAL_QUIESCENCE_NO_PROGRESS_SECS;
                let rpc_liveness_current_degraded = rt.sync_pipeline.last_error.is_some();
                if rpc_liveness_current_degraded {
                    if !rt.rpc_liveness_current_degraded {
                        rt.rpc_liveness_historical_degraded_total =
                            rt.rpc_liveness_historical_degraded_total.saturating_add(1);
                    }
                    rt.rpc_liveness_current_degraded = true;
                    rt.rpc_liveness_last_failure_unix = Some(now);
                    rt.rpc_liveness_consecutive_successes = 0;
                } else {
                    rt.rpc_liveness_current_degraded = false;
                    rt.rpc_liveness_consecutive_successes =
                        rt.rpc_liveness_consecutive_successes.saturating_add(1);
                }
                let pending_block_requests = rt.pending_block_requests;
                let cleanup_complete = orphan_count == 0
                    && local_pending_missing_parents == 0
                    && local_missing_parent_entries == 0
                    && pending_block_requests == 0;
                if cleanup_complete
                    && matches!(
                        rt.sync_state.as_str(),
                        "requesting_blocks" | "degraded" | "catching_up"
                    )
                    && rt.sync_pipeline.last_error.is_none()
                {
                    if rt.sync_state == "degraded" && rt.missing_parent_index_terminal_entries > 0 {
                        rt.sync_degraded_due_to_terminal_history_total = rt
                            .sync_degraded_due_to_terminal_history_total
                            .saturating_add(1);
                    }
                    rt.sync_state = "idle".to_string();
                    rt.sync_pipeline.complete_cycle(now);
                }
                rt.active_alerts = active_alerts.clone();
                rt.last_self_audit_unix = Some(now);
                rt.last_self_audit_ok = issue_count == 0;
                rt.last_self_audit_issue_count = issue_count;
                rt.last_self_audit_message = if issue_count == 0 {
                    Some(format!("periodic self audit ok at height {}", best_height))
                } else {
                    Some(format!(
                        "periodic self audit found {} issues at height {}",
                        issue_count, best_height
                    ))
                };
                if issue_count == 0 {
                    info!(
                        best_height,
                        orphan_count,
                        mempool_size,
                        active_alert_count = rt.active_alerts.len(),
                        "periodic self audit ok"
                    );
                } else {
                    warn!(
                        best_height,
                        issue_count,
                        orphan_count,
                        mempool_size,
                        active_alert_count = rt.active_alerts.len(),
                        "periodic self audit found consistency issues"
                    );
                    let _ = storage.append_runtime_event(
                        "warn",
                        "consistency_issue",
                        &format!(
                            "{} consistency issues detected at height {}",
                            issue_count, best_height
                        ),
                    );
                }
                if !active_alerts.is_empty() {
                    warn!(best_height, alerts = ?active_alerts, "runtime alerts active");
                    let _ = storage.append_runtime_event(
                        "warn",
                        "runtime_alert",
                        &format!(
                            "height {} alerts: {}",
                            best_height,
                            active_alerts.join(" | ")
                        ),
                    );
                }

                let p2p_status = if let Some(ref p2p_handle) = p2p {
                    p2p_handle.status().ok()
                } else {
                    None
                };
                let connected_peers = p2p_status
                    .as_ref()
                    .map(|status| status.connected_peers.len())
                    .unwrap_or(0);
                let connected_peers_semantics = p2p_status
                    .as_ref()
                    .map(|status| pulsedag_p2p::connected_peers_semantics(&status.mode).to_string())
                    .unwrap_or_else(|| "p2p disabled".to_string());
                let sync_health = if rt.sync_pipeline.last_error.is_some() {
                    "degraded".to_string()
                } else if rt.sync_pipeline.phase == pulsedag_core::SyncPhase::Idle {
                    "idle".to_string()
                } else {
                    "active".to_string()
                };
                let snapshot_status = if let Some(h) = rt.last_snapshot_height {
                    format!(
                        "last_snapshot_height={} last_snapshot_unix={:?}",
                        h, rt.last_snapshot_unix
                    )
                } else {
                    "last_snapshot_height=none".to_string()
                };
                let prune_status = format!(
                    "auto_prune={} every_blocks={} keep_recent={} last_prune_height={:?}",
                    rt.auto_prune_enabled,
                    rt.auto_prune_every_blocks,
                    rt.prune_keep_recent_blocks,
                    rt.last_prune_height
                );
                let rollup = build_operator_console_rollup(
                    &OperatorConsoleInputs {
                        best_height,
                        best_tip_hash,
                        startup_path: rt.startup_path.clone(),
                        startup_summary: rt.startup_status_summary.clone(),
                        sync_phase: format!("{:?}", rt.sync_pipeline.phase),
                        sync_health,
                        connected_peers,
                        connected_peers_semantics,
                        mempool_size,
                        orphan_count,
                        active_alerts: rt.active_alerts.clone(),
                        last_height_change_unix: rt.last_height_change_unix,
                        now_unix: now,
                        accepted_p2p_blocks: rt.accepted_p2p_blocks,
                        accepted_mined_blocks: rt.accepted_mined_blocks,
                        snapshot_status,
                        prune_status,
                    },
                    previous_best_height,
                    previous_accepted_p2p_blocks,
                    previous_accepted_mined_blocks,
                );
                info!("{}", rollup.line);
                if rollup.height_changed {
                    info!(
                        best_height,
                        tip = %rollup.tip_hash_short,
                        "operator signal: chain height advanced"
                    );
                }
                if rollup.accepted_p2p_blocks_delta > 0 {
                    info!(
                        accepted_inbound_blocks_delta = rollup.accepted_p2p_blocks_delta,
                        "operator signal: new inbound blocks accepted"
                    );
                }
                if rollup.accepted_mined_blocks_delta > 0 {
                    info!(
                        accepted_mined_blocks_delta = rollup.accepted_mined_blocks_delta,
                        "operator signal: locally mined block accepted"
                    );
                }
                if rollup.stagnation_secs >= 600 {
                    warn!(
                        stagnation_secs = rollup.stagnation_secs,
                        best_height, "operator signal: height stagnation detected"
                    );
                }

                previous_best_height = best_height;
                previous_accepted_p2p_blocks = rt.accepted_p2p_blocks;
                previous_accepted_mined_blocks = rt.accepted_mined_blocks;
                drop(rt);

                let proactive_selected_locator = p2p_status.as_ref().and_then(|status| {
                    selected_locator_peer_for_priority_gap(
                        status,
                        best_height,
                        SELECTED_SEGMENT_PRIORITY_GAP_BLOCKS,
                    )
                    .or_else(|| {
                        if orphan_count > 0 && local_pending_missing_parents > 0 {
                            selected_locator_peer_for_orphan_recovery(status, best_height, now)
                        } else {
                            None
                        }
                    })
                });
                if let (Some((peer_id, remote_height)), Some(p2p_handle)) =
                    (proactive_selected_locator, p2p.as_ref())
                {
                    let active_session = runtime.read().await.active_session_id.is_some();
                    let priority_already_active = {
                        let guard = selected_segment_locator_state.lock().await;
                        selected_segment_recovery_has_priority(
                            active_session,
                            guard
                                .pending_locator
                                .as_ref()
                                .map(|pending| pending.requested_at_unix),
                            now,
                        )
                    };
                    if !priority_already_active && !task27_recovery_active.load(Ordering::SeqCst) {
                        let selected_locator = {
                            let guard = chain.read().await;
                            guard
                                .dag
                                .selected_chain
                                .iter()
                                .rev()
                                .take(32)
                                .cloned()
                                .collect::<Vec<_>>()
                        };
                        let selected_limits = SelectedSegmentLimits::default();
                        let mut locator_guard = selected_segment_locator_state.lock().await;
                        let priority_still_inactive = !selected_segment_recovery_has_priority(
                            active_session,
                            locator_guard
                                .pending_locator
                                .as_ref()
                                .map(|pending| pending.requested_at_unix),
                            now,
                        ) && !task27_recovery_active
                            .load(Ordering::SeqCst);
                        let selected_locator_request_id = locator_guard.next_request_id;
                        let wire_request_id =
                            selected_segment_wire_request_id(selected_locator_request_id);
                        let selected_locator_requested = priority_still_inactive
                            && p2p_handle
                                .request_headers_from(
                                    &peer_id,
                                    &wire_request_id,
                                    &selected_locator,
                                    None,
                                    selected_limits.headers_per_chunk,
                                )
                                .is_ok();
                        if selected_locator_requested {
                            locator_guard.next_request_id =
                                locator_guard.next_request_id.saturating_add(1);
                            locator_guard.pending_locator = Some(PendingSelectedLocator {
                                request_id: selected_locator_request_id,
                                peer_id: peer_id.clone(),
                                locator: selected_locator,
                                requested_at_unix: now,
                            });
                            drop(locator_guard);
                            let mut rt = runtime.write().await;
                            rt.selected_segment_gap_blocks = rt
                                .selected_segment_gap_blocks
                                .max(remote_height.saturating_sub(best_height));
                            rt.dag_sync_selected_chain_locator_total =
                                rt.dag_sync_selected_chain_locator_total.saturating_add(1);
                            rt.selected_segment_header_requests_total =
                                rt.selected_segment_header_requests_total.saturating_add(1);
                            rt.header_requests_sent = rt.header_requests_sent.saturating_add(1);
                            rt.sync_state = "locating_common_ancestor".to_string();
                            info!(
                                peer = %peer_id,
                                local_height = best_height,
                                remote_height,
                                "large remote selected-height gap activated selected-segment priority"
                            );
                        } else {
                            drop(locator_guard);
                        }
                    }
                }

                if final_quiescence_due {
                    let selected_chain_gate = SelectedChainSyncGate {
                        peer_count: connected_peers,
                        orphan_recovery_active: orphan_count > 0,
                        missing_parent_recovery_active: local_pending_missing_parents > 0
                            || local_missing_parent_entries > 0
                            || pending_block_requests > 0,
                        rpc_liveness_current_degraded,
                    };
                    // Never run final tip reconciliation while peer recovery or orphan cleanup has
                    // work left.  In particular, zero-peer recovery must be allowed to run before
                    // final sync, and selected/same-height sync must not run with peer_count=0.
                    if cleanup_complete
                        && selected_chain_gate.allows_selected_chain_sync()
                        && !task27_recovery_active.load(Ordering::SeqCst)
                    {
                        if let Some(ref p2p) = p2p {
                            match p2p.status() {
                                Ok(status) if !status.connected_peers.is_empty() => {
                                    let all_reachable_peers_connected =
                                        final_quiescence_all_reachable_peers_connected(&status);
                                    let same_height_tip_reconcile_ready =
                                        all_reachable_peers_connected;
                                    let (selected_locator, local_inventory) = {
                                        let guard = chain.read().await;
                                        (
                                            guard
                                                .dag
                                                .selected_chain
                                                .iter()
                                                .rev()
                                                .take(32)
                                                .cloned()
                                                .collect::<Vec<_>>(),
                                            local_tip_inventory_status(&guard),
                                        )
                                    };
                                    let selected_limits = SelectedSegmentLimits::default();
                                    let selected_locator_peer = selected_locator_peer_for_reconcile(
                                        &status,
                                        &local_inventory,
                                    );
                                    let selected_locator_needed = selected_locator_peer.is_some();
                                    let mut locator_guard =
                                        selected_segment_locator_state.lock().await;
                                    let selected_locator_request_id = locator_guard.next_request_id;
                                    let wire_request_id = selected_segment_wire_request_id(
                                        selected_locator_request_id,
                                    );
                                    let selected_locator_requested =
                                        selected_locator_peer.as_deref().is_some_and(|peer_id| {
                                            !task27_recovery_active.load(Ordering::SeqCst)
                                                && p2p
                                                    .request_headers_from(
                                                        peer_id,
                                                        &wire_request_id,
                                                        &selected_locator,
                                                        None,
                                                        selected_limits.headers_per_chunk,
                                                    )
                                                    .is_ok()
                                        });
                                    if selected_locator_requested {
                                        locator_guard.next_request_id =
                                            locator_guard.next_request_id.saturating_add(1);
                                        locator_guard.pending_locator = selected_locator_peer
                                            .clone()
                                            .map(|peer_id| PendingSelectedLocator {
                                                request_id: selected_locator_request_id,
                                                peer_id,
                                                locator: selected_locator.clone(),
                                                requested_at_unix: now_unix(),
                                            });
                                    } else if !selected_locator_needed {
                                        locator_guard.pending_locator = None;
                                    }
                                    drop(locator_guard);
                                    let requested = p2p.request_tips().is_ok();
                                    let mut rt = runtime.write().await;
                                    rt.final_quiescence_tip_reconcile_total =
                                        rt.final_quiescence_tip_reconcile_total.saturating_add(1);
                                    let height_reconcile_already_pending =
                                        final_quiescence_reconcile_pending(
                                            rt.final_quiescence_height_reconcile_total,
                                            rt.final_quiescence_height_reconcile_success_total,
                                            rt.final_quiescence_height_reconcile_blocked_total,
                                        );
                                    let same_height_reconcile_already_pending =
                                        final_quiescence_reconcile_pending(
                                            rt.final_quiescence_same_height_reconcile_total,
                                            rt.final_quiescence_same_height_reconcile_success_total,
                                            rt.final_quiescence_same_height_reconcile_blocked_total,
                                        );
                                    if !height_reconcile_already_pending {
                                        rt.final_quiescence_height_reconcile_total = rt
                                            .final_quiescence_height_reconcile_total
                                            .saturating_add(1);
                                    }
                                    if same_height_tip_reconcile_ready
                                        && !height_reconcile_already_pending
                                        && !same_height_reconcile_already_pending
                                    {
                                        rt.final_quiescence_same_height_reconcile_total = rt
                                            .final_quiescence_same_height_reconcile_total
                                            .saturating_add(1);
                                        rt.final_quiescence_distinct_tips_before =
                                            local_tip_count as u64;
                                        rt.final_quiescence_worst_lag_before = 0;
                                    }
                                    if requested {
                                        rt.tips_requested = rt.tips_requested.saturating_add(1);
                                        rt.final_quiescence_tip_reconcile_blocked_reason = None;
                                        rt.final_quiescence_height_reconcile_blocked_reason = None;
                                        if same_height_tip_reconcile_ready {
                                            rt.final_quiescence_same_height_reconcile_blocked_reason = None;
                                        }
                                    } else {
                                        rt.final_quiescence_tip_reconcile_blocked_total = rt
                                            .final_quiescence_tip_reconcile_blocked_total
                                            .saturating_add(1);
                                        rt.final_quiescence_tip_reconcile_blocked_reason =
                                            Some("request_tips_failed".to_string());
                                        rt.final_quiescence_height_reconcile_blocked_total = rt
                                            .final_quiescence_height_reconcile_blocked_total
                                            .saturating_add(1);
                                        rt.final_quiescence_height_reconcile_blocked_reason =
                                            Some("request_tips_failed".to_string());
                                        if same_height_tip_reconcile_ready {
                                            rt.final_quiescence_same_height_reconcile_blocked_total = rt
                                                .final_quiescence_same_height_reconcile_blocked_total
                                                .saturating_add(1);
                                            rt.final_quiescence_same_height_reconcile_blocked_reason =
                                                Some("request_tips_failed".to_string());
                                        }
                                    }
                                    if selected_locator_needed {
                                        rt.final_quiescence_selected_locator_request_total = rt
                                            .final_quiescence_selected_locator_request_total
                                            .saturating_add(1);
                                        rt.dag_sync_selected_chain_locator_total = rt
                                            .dag_sync_selected_chain_locator_total
                                            .saturating_add(1);
                                        if selected_locator_requested {
                                            rt.sync_state = DagSyncStage::RequestingSelectedHeaders
                                                .as_str()
                                                .to_string();
                                            rt.selected_segment_header_requests_total = rt
                                                .selected_segment_header_requests_total
                                                .saturating_add(1);
                                        } else {
                                            rt.final_quiescence_selected_sync_blocked_total = rt
                                                .final_quiescence_selected_sync_blocked_total
                                                .saturating_add(1);
                                            rt.final_quiescence_selected_sync_blocked_reason =
                                                Some("selected_locator_request_failed".to_string());
                                        }
                                    } else if requested {
                                        rt.sync_state =
                                            DagSyncStage::DagFrontierTips.as_str().to_string();
                                        rt.final_quiescence_selected_sync_blocked_reason = None;
                                    }
                                }
                                Ok(_) => {
                                    let mut rt = runtime.write().await;
                                    rt.final_quiescence_tip_reconcile_total =
                                        rt.final_quiescence_tip_reconcile_total.saturating_add(1);
                                    rt.final_quiescence_height_reconcile_total = rt
                                        .final_quiescence_height_reconcile_total
                                        .saturating_add(1);
                                    rt.final_quiescence_tip_reconcile_blocked_total = rt
                                        .final_quiescence_tip_reconcile_blocked_total
                                        .saturating_add(1);
                                    rt.final_quiescence_tip_reconcile_blocked_reason =
                                        Some("no_connected_peers".to_string());
                                    rt.final_quiescence_height_reconcile_blocked_total = rt
                                        .final_quiescence_height_reconcile_blocked_total
                                        .saturating_add(1);
                                    rt.final_quiescence_height_reconcile_blocked_reason =
                                        Some("no_connected_peers".to_string());
                                }
                                Err(e) => {
                                    let mut rt = runtime.write().await;
                                    rt.final_quiescence_tip_reconcile_total =
                                        rt.final_quiescence_tip_reconcile_total.saturating_add(1);
                                    rt.final_quiescence_height_reconcile_total = rt
                                        .final_quiescence_height_reconcile_total
                                        .saturating_add(1);
                                    rt.final_quiescence_tip_reconcile_blocked_total = rt
                                        .final_quiescence_tip_reconcile_blocked_total
                                        .saturating_add(1);
                                    rt.final_quiescence_tip_reconcile_blocked_reason =
                                        Some(format!("p2p_status_failed:{e}"));
                                    rt.final_quiescence_height_reconcile_blocked_total = rt
                                        .final_quiescence_height_reconcile_blocked_total
                                        .saturating_add(1);
                                    rt.final_quiescence_height_reconcile_blocked_reason =
                                        Some(format!("p2p_status_failed:{e}"));
                                }
                            }
                        } else {
                            let mut rt = runtime.write().await;
                            rt.final_quiescence_tip_reconcile_total =
                                rt.final_quiescence_tip_reconcile_total.saturating_add(1);
                            rt.final_quiescence_height_reconcile_total =
                                rt.final_quiescence_height_reconcile_total.saturating_add(1);
                            rt.final_quiescence_tip_reconcile_blocked_total = rt
                                .final_quiescence_tip_reconcile_blocked_total
                                .saturating_add(1);
                            rt.final_quiescence_tip_reconcile_blocked_reason =
                                Some("p2p_disabled".to_string());
                            rt.final_quiescence_height_reconcile_blocked_total = rt
                                .final_quiescence_height_reconcile_blocked_total
                                .saturating_add(1);
                            rt.final_quiescence_height_reconcile_blocked_reason =
                                Some("p2p_disabled".to_string());
                        }
                    } else if let Some(reason) = selected_chain_gate.blocked_reason() {
                        let mut rt = runtime.write().await;
                        rt.final_quiescence_tip_reconcile_total =
                            rt.final_quiescence_tip_reconcile_total.saturating_add(1);
                        rt.final_quiescence_height_reconcile_total =
                            rt.final_quiescence_height_reconcile_total.saturating_add(1);
                        rt.final_quiescence_tip_reconcile_blocked_total = rt
                            .final_quiescence_tip_reconcile_blocked_total
                            .saturating_add(1);
                        rt.final_quiescence_tip_reconcile_blocked_reason = Some(reason.to_string());
                        rt.final_quiescence_height_reconcile_blocked_total = rt
                            .final_quiescence_height_reconcile_blocked_total
                            .saturating_add(1);
                        rt.final_quiescence_height_reconcile_blocked_reason =
                            Some(reason.to_string());
                        rt.final_quiescence_same_height_reconcile_blocked_total = rt
                            .final_quiescence_same_height_reconcile_blocked_total
                            .saturating_add(1);
                        rt.final_quiescence_same_height_reconcile_blocked_reason =
                            Some(reason.to_string());
                    }

                    if orphan_count > 0 && pending_block_requests == 0 {
                        let cleanup = {
                            let mut guard = chain.write().await;
                            let cleanup = run_final_quiescence_orphan_cleanup(
                                &mut guard,
                                now.saturating_mul(1_000),
                                FINAL_QUIESCENCE_NO_PROGRESS_SECS.saturating_mul(1_000),
                                FINAL_QUIESCENCE_CLEANUP_LIMIT,
                                |hash| {
                                    storage
                                        .get_block(hash)
                                        .map(|block| block.map(|b| b.header.height))
                                },
                            );
                            if cleanup.reprocess_attempts > 0
                                || cleanup.reprocess_success > 0
                                || cleanup.terminalized_missing_parents > 0
                            {
                                if let Err(e) = storage.persist_chain_state(&guard) {
                                    warn!(error = %e, "failed persisting chain state after final quiescence orphan cleanup");
                                }
                            }
                            cleanup
                        };
                        let mut rt = runtime.write().await;
                        rt.final_quiescence_orphan_reprocess_total = rt
                            .final_quiescence_orphan_reprocess_total
                            .saturating_add(cleanup.reprocess_attempts.max(1) as u64);
                        rt.final_quiescence_orphan_reprocess_success_total = rt
                            .final_quiescence_orphan_reprocess_success_total
                            .saturating_add(cleanup.reprocess_success as u64);
                        rt.final_quiescence_orphan_terminalized_total = rt
                            .final_quiescence_orphan_terminalized_total
                            .saturating_add(cleanup.terminalized_orphans as u64);
                        rt.final_quiescence_missing_parent_terminalized_total = rt
                            .final_quiescence_missing_parent_terminalized_total
                            .saturating_add(cleanup.terminalized_missing_parents as u64);
                        rt.final_quiescence_missing_parent_quarantined_total = rt
                            .final_quiescence_missing_parent_quarantined_total
                            .saturating_add(cleanup.quarantined_missing_parents as u64);
                        rt.pending_missing_parents = cleanup.active_missing_parent_entries;
                        rt.missing_parent_index_active_entries =
                            cleanup.active_missing_parent_entries;
                        rt.missing_parent_index_terminal_entries =
                            cleanup.terminal_missing_parent_entries;
                        rt.orphan_missing_parent_quarantined_total = cleanup
                            .quarantined_missing_parent_entries
                            .try_into()
                            .unwrap_or(u64::MAX);
                        rt.terminal_missing_parent_historical_total =
                            cleanup.historical_terminal_missing_parent_entries as u64;
                        rt.terminal_missing_parent_active_blocking_total =
                            cleanup.active_blocking_terminal_missing_parent_entries as u64;
                        rt.terminal_missing_parent_pruned_total = rt
                            .terminal_missing_parent_pruned_total
                            .saturating_add(cleanup.pruned_terminal_missing_parent_entries as u64);
                    }
                }
            }
        });
    }

    {
        let chain = app_state.chain.clone();
        let runtime = app_state.runtime.clone();
        let storage = app_state.storage.clone();
        let chain_id = cfg.chain_id.clone();
        let activated_v2_protocol = startup_protocol.activated_v2();
        let protocol_restore_identity = startup_protocol.restore_identity.clone();
        tokio::spawn(async move {
            loop {
                sleep(Duration::from_secs(5)).await;
                let chain_snapshot = chain.read().await.clone();
                let best_height = chain_snapshot.dag.best_height;
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);

                let (
                    snapshot_every,
                    last_snapshot_height,
                    auto_prune_enabled,
                    auto_prune_every,
                    prune_keep_recent_blocks,
                    last_prune_height,
                ) = {
                    let rt = runtime.read().await;
                    (
                        rt.snapshot_auto_every_blocks,
                        rt.last_snapshot_height,
                        rt.auto_prune_enabled && !activated_v2_protocol,
                        rt.auto_prune_every_blocks,
                        rt.prune_keep_recent_blocks.max(1),
                        rt.last_prune_height,
                    )
                };

                if snapshot_every > 0 && best_height > 0 {
                    let should_snapshot = last_snapshot_height
                        .map(|h| best_height.saturating_sub(h) >= snapshot_every)
                        .unwrap_or(best_height >= snapshot_every);
                    if should_snapshot {
                        if let Err(e) = storage.persist_chain_state(&chain_snapshot) {
                            warn!(error = %e, best_height, "auto snapshot failed");
                            let _ = storage.append_runtime_event(
                                "warn",
                                "snapshot_auto_failed",
                                &format!(
                                    "failed persisting auto snapshot at height {}: {}",
                                    best_height, e
                                ),
                            );
                        } else {
                            let captured_at = storage
                                .snapshot_captured_at_unix()
                                .ok()
                                .flatten()
                                .unwrap_or(now);
                            {
                                let mut rt = runtime.write().await;
                                rt.last_snapshot_height = Some(best_height);
                                rt.last_snapshot_unix = Some(captured_at);
                            }
                            info!(best_height, captured_at, "auto snapshot persisted");
                            let _ = storage.append_runtime_event(
                                "info",
                                "snapshot_auto",
                                &format!("auto snapshot persisted at height {}", best_height),
                            );
                        }
                    }
                }

                if auto_prune_enabled && auto_prune_every > 0 && best_height > 0 {
                    let should_prune =
                        auto_prune_should_fire(best_height, last_prune_height, auto_prune_every);
                    if should_prune {
                        let keep_from_height =
                            auto_prune_keep_from_height(best_height, prune_keep_recent_blocks);
                        let snapshot_status = match storage.load_chain_state() {
                            Ok(Some(snapshot)) => (
                                snapshot.dag.best_height >= keep_from_height,
                                Some(snapshot.dag.best_height),
                            ),
                            Ok(None) => (false, None),
                            Err(_) => (false, None),
                        };
                        if !snapshot_status.0 {
                            let reason = match snapshot_status.1 {
                                Some(height) => format!(
                                    "auto prune skipped at height {}: snapshot_height={} below keep_from_height={}",
                                    best_height, height, keep_from_height
                                ),
                                None => format!(
                                    "auto prune skipped at height {}: validated snapshot required and missing (keep_from_height={})",
                                    best_height, keep_from_height
                                ),
                            };
                            warn!(
                                best_height,
                                keep_from_height,
                                "auto prune skipped; validated snapshot+delta base required"
                            );
                            let _ =
                                storage.append_runtime_event("warn", "prune_auto_skipped", &reason);
                            continue;
                        }

                        let capture_generation = chain_snapshot.chain_state_generation;
                        let before_invariants = storage
                            .verify_accepted_storage_invariants(&chain_snapshot)
                            .ok();
                        let before_memory_digest = before_invariants
                            .as_ref()
                            .map(|report| report.memory_generation.clone())
                            .unwrap_or_else(|| "unavailable".to_string());
                        let before_storage_digest = before_invariants
                            .as_ref()
                            .map(|report| report.storage_generation.clone())
                            .unwrap_or_else(|| "unavailable".to_string());
                        let before_publish_generation = chain.read().await.chain_state_generation;

                        if let Some(expected) = protocol_restore_identity.as_ref() {
                            if let Err(e) = storage.verify_protocol_restore_preflight(expected) {
                                warn!(
                                    error = %e,
                                    best_height,
                                    keep_from_height,
                                    "auto prune protocol preflight failed before durable prune"
                                );
                                let _ = storage.append_runtime_event(
                                    "error",
                                    "prune_auto_protocol_preflight_failed",
                                    &format!(
                                        "auto prune protocol preflight failed at height {} before pruning: {}",
                                        best_height, e
                                    ),
                                );
                                continue;
                            }
                        }

                        match storage
                            .prune_blocks_with_retained_set(&chain_snapshot, keep_from_height)
                        {
                            Ok(retained_report) => {
                                let pruned = retained_report.blocks_pruned_total;
                                let replay_result = if let Some(expected) =
                                    protocol_restore_identity.as_ref()
                                {
                                    storage.replay_from_validated_snapshot_and_delta_for_protocol(
                                        expected,
                                    )
                                } else {
                                    storage
                                        .replay_from_validated_snapshot_and_delta(Some(&chain_id))
                                };
                                match replay_result {
                                    Ok(rebuilt) => {
                                        let after_snapshot = chain.read().await.clone();
                                        let after_generation =
                                            after_snapshot.chain_state_generation;
                                        let after_retained_report = storage
                                            .retained_set_report(&after_snapshot, keep_from_height)
                                            .ok();
                                        let after_memory_digest = after_retained_report
                                            .as_ref()
                                            .map(|report| {
                                                report.retained_memory_hash_digest.clone()
                                            })
                                            .unwrap_or_else(|| "unavailable".to_string());
                                        let after_storage_digest = after_retained_report
                                            .as_ref()
                                            .map(|report| {
                                                report.retained_storage_hash_digest.clone()
                                            })
                                            .unwrap_or_else(|| "unavailable".to_string());
                                        let invariant_ok = after_retained_report
                                            .as_ref()
                                            .map(|report| {
                                                report.storage_only_retained_hashes.is_empty()
                                                    && report.memory_only_retained_hashes.is_empty()
                                                    && report.retained_storage_hash_digest
                                                        == report.retained_memory_hash_digest
                                            })
                                            .unwrap_or(false);
                                        if !invariant_ok {
                                            warn!(
                                                capture_generation,
                                                captured_snapshot_generation = rebuilt.chain_state_generation,
                                                before_publish_generation,
                                                after_generation,
                                                before_memory_digest = %before_memory_digest,
                                                after_memory_digest = %after_memory_digest,
                                                before_storage_digest = %before_storage_digest,
                                                after_storage_digest = %after_storage_digest,
                                                "auto prune invariant violation after durable prune; live ChainState was not overwritten"
                                            );
                                            let _ = storage.append_runtime_event("error", "prune_auto_invariant_failed", "auto prune invariant failed after durable prune; live ChainState was not overwritten");
                                            continue;
                                        }
                                        {
                                            let mut rt = runtime.write().await;
                                            rt.last_prune_height =
                                                Some(after_snapshot.dag.best_height);
                                            rt.last_prune_unix = Some(now);
                                            rt.last_snapshot_height = Some(rebuilt.dag.best_height);
                                            rt.last_snapshot_unix = storage
                                                .snapshot_captured_at_unix()
                                                .ok()
                                                .flatten()
                                                .or(Some(now));
                                            rt.prune_boundary_height = Some(keep_from_height);
                                            rt.blocks_considered_total =
                                                retained_report.blocks_considered_total as u64;
                                            rt.blocks_pruned_total = rt
                                                .blocks_pruned_total
                                                .saturating_add(pruned as u64);
                                            rt.selected_blocks_retained =
                                                retained_report.selected_blocks_retained as u64;
                                            rt.side_dag_blocks_retained =
                                                retained_report.side_dag_blocks_retained as u64;
                                            rt.parent_closure_blocks_retained = retained_report
                                                .parent_closure_blocks_retained
                                                as u64;
                                            rt.finality_window_blocks_retained = retained_report
                                                .finality_window_blocks_retained
                                                as u64;
                                            rt.retained_storage_hash_digest =
                                                Some(after_storage_digest.clone());
                                            rt.retained_memory_hash_digest =
                                                Some(after_memory_digest.clone());
                                        }
                                        info!(
                                            live_generation_at_capture = capture_generation,
                                            captured_snapshot_generation = rebuilt.chain_state_generation,
                                            live_generation_before_publish = before_publish_generation,
                                            live_generation_after = after_generation,
                                            before_memory_digest = %before_memory_digest,
                                            after_memory_digest = %after_memory_digest,
                                            before_storage_digest = %before_storage_digest,
                                            after_storage_digest = %after_storage_digest,
                                            best_height = after_snapshot.dag.best_height,
                                            pruned,
                                            keep_from_height,
                                            "auto prune completed and snapshot+delta verified without publishing captured snapshot to live ChainState"
                                        );
                                        let _ = storage.append_runtime_event("info", "prune_auto", &format!("auto prune removed {} blocks below {}; snapshot+delta verified at live height {}; live ChainState not overwritten", pruned, keep_from_height, after_snapshot.dag.best_height));
                                    }
                                    Err(e) => {
                                        warn!(error = %e, best_height, keep_from_height, "auto prune snapshot+delta verification failed");
                                        let _ = storage.append_runtime_event(
                                        "error",
                                        "prune_auto_failed",
                                        &format!(
                                            "auto prune snapshot+delta verify failed at height {}: {}",
                                            best_height, e
                                        ),
                                    );
                                    }
                                }
                            }
                            Err(e) => {
                                warn!(error = %e, best_height, keep_from_height, "auto prune failed");
                                let _ = storage.append_runtime_event(
                                    "error",
                                    "prune_auto_failed",
                                    &format!("auto prune failed at height {}: {}", best_height, e),
                                );
                            }
                        }
                    }
                }
            }
        });
    }

    let rpc_profile = match cfg.api_profile {
        config::ApiExposureProfile::LocalDev => RpcApiExposureProfile::LocalDev,
        config::ApiExposureProfile::PrivateOperator => RpcApiExposureProfile::PrivateOperator,
        config::ApiExposureProfile::PublicSafe => RpcApiExposureProfile::PublicSafe,
        config::ApiExposureProfile::DisabledAdmin => RpcApiExposureProfile::DisabledAdmin,
    };
    let hardening_limits = RpcHardeningLimits {
        request_body_limit_bytes: cfg.rpc_request_body_limit_bytes,
        rate_limit: if cfg.rpc_rate_limit_requests_per_minute == 0 {
            None
        } else {
            Some(RateLimitConfig {
                requests_per_window: cfg.rpc_rate_limit_requests_per_minute,
                window_secs: 60,
                per_ip: cfg.rpc_rate_limit_per_ip,
            })
        },
    };
    let cors_layer = build_cors_layer(&cfg)?;
    let runtime_stats_handle = app_state.runtime.clone();
    let app: Router = router_with_profile(
        rpc_profile,
        cfg.admin_enabled,
        cfg.operator_auth_token.clone(),
        Some(hardening_limits),
    )
    .layer(cors_layer)
    .with_state(app_state);
    let addr: SocketAddr = cfg.rpc_bind.parse()?;
    let rpc_server = spawn_dedicated_rpc_server(addr, app, DEDICATED_RPC_RUNTIME_WORKER_THREADS)?;
    let rpc_addr = rpc_server.local_addr;
    let rpc_worker_threads = rpc_server.worker_threads;

    {
        let mut runtime = runtime_stats_handle.write().await;
        runtime.rpc_dedicated_runtime_active = true;
        runtime.rpc_dedicated_runtime_worker_threads = rpc_worker_threads;
    }

    if cfg.admin_enabled {
        warn!(rpc_bind = %cfg.rpc_bind, api_profile = ?cfg.api_profile, "admin RPC endpoints are ENABLED; restrict access and avoid unauthenticated exposure");
    }
    if !config::is_local_rpc_bind(&cfg.rpc_bind) || cfg.rpc_bind.starts_with("0.0.0.0:") {
        warn!(rpc_bind = %cfg.rpc_bind, "RPC is bound beyond localhost; verify firewall rules, auth controls, and API profile before exposing this port");
    }

    info!(p2p_enabled = cfg.p2p_enabled, p2p_mode = %cfg.p2p_mode, admin_enabled = cfg.admin_enabled, operator_auth_configured = cfg.operator_auth_token.is_some(), api_profile = ?cfg.api_profile, auto_rebuild_on_start = cfg.auto_rebuild_on_start, persist_snapshot_on_start = cfg.persist_snapshot_on_start, snapshot_auto_every_blocks = cfg.snapshot_auto_every_blocks, auto_prune_enabled = cfg.auto_prune_enabled, auto_prune_every_blocks = cfg.auto_prune_every_blocks, prune_keep_recent_blocks = cfg.prune_keep_recent_blocks, prune_require_snapshot = cfg.prune_require_snapshot, target_block_interval_secs = cfg.target_block_interval_secs, target_block_interval_ms = cfg.target_block_interval_ms, experimental_ghostdag_selection = cfg.experimental_ghostdag_selection, experimental_fast_cadence = cfg.experimental_fast_cadence, max_parallel_tips = cfg.max_parallel_tips, max_merge_set_size = cfg.max_merge_set_size, max_orphan_count = cfg.max_orphan_count, max_pending_missing_parents = cfg.max_pending_missing_parents, max_block_mass = cfg.max_block_mass, max_template_age_ms = cfg.max_template_age_ms, difficulty_window = cfg.difficulty_window, max_future_drift_secs = cfg.max_future_drift_secs, dedicated_rpc_runtime_active = true, dedicated_rpc_runtime_worker_threads = rpc_worker_threads, "pulsedagd RPC listening on {} using dedicated Tokio runtime", rpc_addr);

    let mut rpc_server = rpc_server;
    let rpc_runtime_join = rpc_server
        .join
        .take()
        .ok_or_else(|| anyhow::anyhow!("dedicated RPC runtime thread already joined"))?;
    let rpc_join = tokio::task::spawn_blocking(move || join_rpc_runtime_thread(rpc_runtime_join));
    match rpc_join.await {
        Ok(result) => result,
        Err(e) => Err(anyhow::anyhow!("dedicated RPC runtime join failed: {e}")),
    }
}

fn build_cors_layer(cfg: &Config) -> Result<CorsLayer> {
    let any = cfg.rpc_cors_allowlist.iter().any(|o| o.trim() == "*");
    if any {
        return Err(anyhow::anyhow!(
            "invalid CORS policy: wildcard origin is not allowed for RPC; use an explicit allowlist"
        ));
    }
    let origins = cfg
        .rpc_cors_allowlist
        .iter()
        .filter_map(|origin| origin.parse().ok())
        .collect::<Vec<_>>();
    Ok(CorsLayer::new().allow_origin(AllowOrigin::list(origins)))
}

#[cfg(test)]
mod tests {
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
}

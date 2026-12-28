//! Connection shaping: topology buckets, connected-peer accounting
//! diagnostics, the refresh of connected peers from health and the adaptive
//! connection slot budget. Behaviour-preserving extraction from `lib.rs`
//! (#1621).

use super::*;

pub(super) fn topology_bucket_for_peer(peer_id: &str) -> usize {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    peer_id.hash(&mut hasher);
    (hasher.finish() as usize) % TOPOLOGY_BUCKET_COUNT.max(1)
}

pub(super) fn topology_stats_for_connected_peers(peers: &[String]) -> (usize, usize, u16, u16) {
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

pub(super) fn connectivity_accounting_diagnostics(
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

pub(super) fn refresh_connected_peers_from_health(state: &mut InnerState) {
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

pub(super) fn adaptive_connection_slot_budget(state: &InnerState, now: u64) -> usize {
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

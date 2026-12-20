//! Selected-tip inventory: the local inventory this node advertises and the
//! bounded, expiring record of what authenticated peers advertised.
//! Behaviour-preserving extraction from `lib.rs` (#1621).

use super::*;

pub(super) fn next_local_tip_inventory(state: &mut InnerState, mut inventory: TipInventoryStatus) {
    state.local_tip_inventory_generation = state.local_tip_inventory_generation.saturating_add(1);
    inventory.inventory_generation = state.local_tip_inventory_generation;
    if inventory.observed_at_unix == 0 {
        inventory.observed_at_unix = now_unix();
    }
    state.local_tip_inventory = Some(inventory);
}

pub(super) fn current_tip_inventory(
    state: &InnerState,
    chain_id: &str,
) -> Option<TipInventoryStatus> {
    state.local_tip_inventory.as_ref().map(|inventory| {
        let mut inventory = inventory.clone();
        inventory.chain_id = chain_id.to_string();
        inventory
    })
}

pub(super) fn current_tip_inventory_for_send(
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

pub(super) fn periodic_authenticated_get_tips_inventory(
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

pub(super) fn valid_tip_inventory_shape(inventory: &TipInventoryStatus) -> bool {
    match (&inventory.selected_tip, inventory.selected_height) {
        (Some(tip), Some(_)) if !tip.is_empty() => true,
        (None, None) => true,
        _ => false,
    }
}

pub(super) fn prune_remote_tip_inventory(state: &mut InnerState, now: u64) {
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

pub(super) fn note_remote_tip_inventory(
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

pub(super) fn remote_tip_inventory_snapshot(
    state: &mut InnerState,
) -> Vec<RemoteSelectedTipStatus> {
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

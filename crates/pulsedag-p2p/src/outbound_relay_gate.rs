//! Outbound relay gate: per-id dedup windows, the transaction relay budget
//! and the recovery-rebroadcast allowance applied before publishing.
//! Behaviour-preserving extraction from `lib.rs` (#1621).

use super::*;

pub(super) fn should_relay_outbound_tx(state: &mut InnerState, id: &str, now: u64) -> bool {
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

pub(super) fn admit_tx_relay_under_budget(
    state: &mut InnerState,
    tx_id: &str,
    fee: u64,
    now: u64,
) -> bool {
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

pub(super) fn record_outbound_tx_relay(state: &mut InnerState, id: &str, now: u64) {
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

pub(super) fn should_relay_outbound_block(state: &mut InnerState, id: &str, now: u64) -> bool {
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

pub(super) fn should_allow_recovery_rebroadcast(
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

pub(super) fn message_id_hash(id: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut hasher);
    hasher.finish()
}

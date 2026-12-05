//! Bootnode parsing, reconnect eligibility and reconnect accounting.

use super::{mode_connected_peers_are_real_network, InnerState};
use libp2p::{Multiaddr, PeerId};
use std::sync::{Arc, Mutex};

pub(super) fn parse_bootnode_multiaddr(input: &str) -> Option<(PeerId, Multiaddr)> {
    let address = input.parse::<Multiaddr>().ok()?;
    let mut peer_id = None;
    for protocol in address.iter() {
        if let libp2p::multiaddr::Protocol::P2p(id) = protocol {
            peer_id = Some(id);
        }
    }
    peer_id.map(|id| (id, address))
}

pub(super) fn parse_bootstrap(bootstrap: &[String]) -> Vec<(PeerId, Multiaddr)> {
    bootstrap
        .iter()
        .filter_map(|addr| parse_bootnode_multiaddr(addr))
        .collect()
}

pub(super) fn is_configured_bootnode_peer(guard: &InnerState, peer_id: &PeerId) -> bool {
    let peer = peer_id.to_string();
    guard
        .bootnodes_configured
        .iter()
        .any(|addr| addr.contains(&peer))
}

fn bootnode_generic_cooldown_active(state: &InnerState, peer_id: &PeerId, now: u64) -> bool {
    state
        .peer_book
        .get(&peer_id.to_string())
        .is_some_and(|health| health.next_retry_unix > now || health.suppressed_until_unix > now)
}

fn has_useful_connected_peers(state: &InnerState) -> bool {
    !state.connected_peers.is_empty()
}

pub(super) fn should_force_bootnode_redial_for_peer(state: &InnerState, peer_id: &str) -> bool {
    mode_connected_peers_are_real_network(&state.mode)
        && !state.bootnodes_configured.is_empty()
        && !has_useful_connected_peers(state)
        && state.active_connections.is_empty()
        && !state.pending_bootnode_dials.contains(peer_id)
}

pub(super) fn isolated_bootnode_reconnect_active(state: &InnerState) -> bool {
    mode_connected_peers_are_real_network(&state.mode)
        && !state.bootnodes_configured.is_empty()
        && !has_useful_connected_peers(state)
        && (!state.pending_bootnode_dials.is_empty() || !state.bootnode_next_redial_at.is_empty())
}

pub(super) fn record_bootnode_reconnect_schedule(
    inner: &Arc<Mutex<InnerState>>,
    peer_id: &PeerId,
    now: u64,
) -> bool {
    inner
        .lock()
        .map(|mut guard| {
            let generic_cooldown_active = bootnode_generic_cooldown_active(&guard, peer_id, now);
            guard.bootnode_redial_attempts = guard.bootnode_redial_attempts.saturating_add(1);
            guard.bootnode_reconnect_scheduled_total =
                guard.bootnode_reconnect_scheduled_total.saturating_add(1);
            let peer_key = peer_id.to_string();
            let zero_peer_isolated = mode_connected_peers_are_real_network(&guard.mode)
                && guard.connected_peers.is_empty()
                && guard.active_connections.is_empty()
                && !guard.bootnodes_configured.is_empty()
                && !guard.pending_bootnode_dials.contains(&peer_key)
                && !guard.peer_zero_reconnect_pending.contains(&peer_key);
            if zero_peer_isolated {
                guard.peer_zero_reconnect_pending.insert(peer_key);
                guard.peer_zero_reconnect_attempt_total =
                    guard.peer_zero_reconnect_attempt_total.saturating_add(1);
                guard.last_peer_reconnect_blocked_reason = None;
            }
            if generic_cooldown_active {
                guard.bootnode_reconnect_skipped_cooldown_total = guard
                    .bootnode_reconnect_skipped_cooldown_total
                    .saturating_add(1);
                guard.bootnode_reconnect_forced_from_cooldown_total = guard
                    .bootnode_reconnect_forced_from_cooldown_total
                    .saturating_add(1);
            }
            generic_cooldown_active
        })
        .unwrap_or(false)
}

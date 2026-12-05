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

/// True when `peer_id` is the target peer of a configured bootnode address.
///
/// Compares the parsed `PeerId` (the final `/p2p/` component), not a substring
/// of the address text: in a relayed address such as
/// `/ip4/../p2p/RELAY/p2p-circuit/p2p/TARGET` only TARGET is the bootnode.
pub(super) fn is_configured_bootnode_peer(guard: &InnerState, peer_id: &PeerId) -> bool {
    guard
        .bootnodes_configured
        .iter()
        .filter_map(|addr| parse_bootnode_multiaddr(addr))
        .any(|(configured, _)| configured == *peer_id)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PeerHealth, P2P_MODE_LIBP2P_REAL};
    use libp2p::identity::Keypair;

    fn peer() -> PeerId {
        PeerId::from(Keypair::generate_ed25519().public())
    }

    fn addr(peer: &PeerId) -> String {
        format!("/ip4/10.0.0.1/tcp/30333/p2p/{peer}")
    }

    /// Real-network node with one configured bootnode and no connections.
    fn isolated(boot: &PeerId) -> InnerState {
        InnerState {
            mode: P2P_MODE_LIBP2P_REAL.to_string(),
            bootnodes_configured: vec![addr(boot)],
            ..InnerState::default()
        }
    }

    #[test]
    fn parses_multiaddr_with_peer_id() {
        let p = peer();
        let (id, ma) = parse_bootnode_multiaddr(&addr(&p)).expect("valid bootnode");
        assert_eq!(id, p);
        assert_eq!(ma.to_string(), addr(&p));
    }

    #[test]
    fn rejects_multiaddr_without_peer_id_or_malformed() {
        assert!(parse_bootnode_multiaddr("/ip4/10.0.0.1/tcp/30333").is_none());
        assert!(parse_bootnode_multiaddr("not-a-multiaddr").is_none());
        assert!(parse_bootnode_multiaddr("").is_none());
    }

    #[test]
    fn parse_bootstrap_keeps_only_valid_entries_in_order() {
        let (a, b) = (peer(), peer());
        let input = vec![
            addr(&a),
            "garbage".into(),
            "/ip4/1.2.3.4/tcp/1".into(),
            addr(&b),
        ];
        let ids: Vec<PeerId> = parse_bootstrap(&input)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(ids, vec![a, b]);
    }

    #[test]
    fn configured_bootnode_peer_is_recognized() {
        let (boot, other) = (peer(), peer());
        let state = isolated(&boot);
        assert!(is_configured_bootnode_peer(&state, &boot));
        assert!(!is_configured_bootnode_peer(&state, &other));
    }

    #[test]
    fn relay_in_circuit_address_is_not_a_configured_bootnode() {
        let (relay, target) = (peer(), peer());
        let state = InnerState {
            bootnodes_configured: vec![format!(
                "/ip4/10.0.0.1/tcp/30333/p2p/{relay}/p2p-circuit/p2p/{target}"
            )],
            ..InnerState::default()
        };
        assert!(is_configured_bootnode_peer(&state, &target));
        assert!(!is_configured_bootnode_peer(&state, &relay));
    }

    #[test]
    fn malformed_or_peerless_entries_never_match() {
        let p = peer();
        let state = InnerState {
            bootnodes_configured: vec![
                format!("garbage-{p}"),
                "/ip4/10.0.0.1/tcp/30333".into(),
                format!("/dns4/{p}.example/tcp/30333"),
            ],
            ..InnerState::default()
        };
        assert!(!is_configured_bootnode_peer(&state, &p));
    }

    #[test]
    fn forced_redial_only_when_real_isolated_and_not_pending() {
        let boot = peer();
        let key = boot.to_string();
        let mut state = isolated(&boot);
        assert!(should_force_bootnode_redial_for_peer(&state, &key));

        state.pending_bootnode_dials.insert(key.clone());
        assert!(!should_force_bootnode_redial_for_peer(&state, &key));
        state.pending_bootnode_dials.clear();

        state.connected_peers.push(peer().to_string());
        assert!(!should_force_bootnode_redial_for_peer(&state, &key));
        state.connected_peers.clear();

        state.active_connections.insert(peer().to_string(), 1);
        assert!(!should_force_bootnode_redial_for_peer(&state, &key));
        state.active_connections.clear();

        state.mode = "simulated".into();
        assert!(!should_force_bootnode_redial_for_peer(&state, &key));

        let mut no_boot = isolated(&boot);
        no_boot.bootnodes_configured.clear();
        assert!(!should_force_bootnode_redial_for_peer(&no_boot, &key));
    }

    #[test]
    fn isolated_reconnect_active_requires_pending_or_scheduled_redial() {
        let boot = peer();
        let mut state = isolated(&boot);
        assert!(!isolated_bootnode_reconnect_active(&state));

        state.pending_bootnode_dials.insert(boot.to_string());
        assert!(isolated_bootnode_reconnect_active(&state));
        state.pending_bootnode_dials.clear();

        state.bootnode_next_redial_at.insert(boot.to_string(), 100);
        assert!(isolated_bootnode_reconnect_active(&state));

        state.connected_peers.push(peer().to_string());
        assert!(!isolated_bootnode_reconnect_active(&state));
    }

    #[test]
    fn schedule_counts_zero_peer_attempt_once_and_reports_no_cooldown() {
        let boot = peer();
        let inner = Arc::new(Mutex::new(isolated(&boot)));
        assert!(!record_bootnode_reconnect_schedule(&inner, &boot, 1_000));
        assert!(!record_bootnode_reconnect_schedule(&inner, &boot, 1_001));
        let g = inner.lock().unwrap();
        assert_eq!(g.bootnode_redial_attempts, 2);
        assert_eq!(g.bootnode_reconnect_scheduled_total, 2);
        // Second call sees the peer already pending: counted once.
        assert_eq!(g.peer_zero_reconnect_attempt_total, 1);
        assert!(g.peer_zero_reconnect_pending.contains(&boot.to_string()));
        assert_eq!(g.bootnode_reconnect_skipped_cooldown_total, 0);
        assert_eq!(g.last_peer_reconnect_blocked_reason, None);
    }

    #[test]
    fn schedule_reports_and_counts_generic_cooldown() {
        for (retry, suppressed) in [(2_000, 0), (0, 2_000)] {
            let boot = peer();
            let mut state = isolated(&boot);
            state.peer_book.insert(
                boot.to_string(),
                PeerHealth {
                    next_retry_unix: retry,
                    suppressed_until_unix: suppressed,
                    ..PeerHealth::default()
                },
            );
            let inner = Arc::new(Mutex::new(state));
            assert!(record_bootnode_reconnect_schedule(&inner, &boot, 1_000));
            let g = inner.lock().unwrap();
            assert_eq!(g.bootnode_reconnect_skipped_cooldown_total, 1);
            assert_eq!(g.bootnode_reconnect_forced_from_cooldown_total, 1);
        }
    }

    #[test]
    fn expired_cooldown_is_not_active() {
        let boot = peer();
        let mut state = isolated(&boot);
        state.peer_book.insert(
            boot.to_string(),
            PeerHealth {
                next_retry_unix: 999,
                suppressed_until_unix: 1_000,
                ..PeerHealth::default()
            },
        );
        assert!(!bootnode_generic_cooldown_active(&state, &boot, 1_000));
        assert!(bootnode_generic_cooldown_active(&state, &boot, 998));
    }

    #[test]
    fn poisoned_lock_schedules_nothing() {
        let boot = peer();
        let inner = Arc::new(Mutex::new(isolated(&boot)));
        let clone = Arc::clone(&inner);
        let _ = std::thread::spawn(move || {
            let _g = clone.lock().unwrap();
            panic!("poison");
        })
        .join();
        assert!(!record_bootnode_reconnect_schedule(&inner, &boot, 1_000));
    }
}

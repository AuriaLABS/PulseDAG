//! Peer health classification: lifecycle and recovery tiers, recovery
//! reasons, score components, sync eligibility, health state labels and the
//! aggregate peer recovery snapshot. Behaviour-preserving extraction from
//! `lib.rs` (#1621).

use super::*;

pub(super) fn peer_lifecycle_tier(health: &PeerHealth, now: u64) -> &'static str {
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

pub(super) fn peer_recovery_tier(health: &PeerHealth, now: u64) -> &'static str {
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

pub(super) fn peer_recovery_reason(health: &PeerHealth, now: u64) -> Option<String> {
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

pub(super) fn peer_score_components(health: &PeerHealth, now: u64) -> PeerScoreComponents {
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

pub(super) fn peer_rate_limited_recently(health: &PeerHealth, now: u64) -> bool {
    health.last_rate_limited_unix.is_some_and(|last| {
        now.saturating_sub(last) <= PEER_INBOUND_RATE_WINDOW_SECS.saturating_mul(4)
    })
}

pub(super) fn peer_eligible_for_sync(
    peer_id: &str,
    health: &PeerHealth,
    active: bool,
    _now: u64,
) -> bool {
    active && health.connected && health.chain_id_compatible && is_valid_peer_id(peer_id)
}

pub(super) fn peer_health_states(
    peer_id: &str,
    health: &PeerHealth,
    active: bool,
    now: u64,
) -> Vec<String> {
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

pub(super) fn peer_recovery_snapshot(state: &InnerState) -> PeerRecoverySnapshot {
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

//! Inbound admission: the seen caches that suppress duplicates, the
//! per-second transaction and unique-block budgets, message classes and the
//! per-peer inbound rate limits. Behaviour-preserving extraction from
//! `lib.rs` (#1621).

use super::*;

pub(super) fn trim_old_entries(seen: &mut HashMap<String, u64>, now: u64, window_secs: u64) {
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

pub(super) fn trim_inbound_seen_cache(state: &mut InnerState, now: u64, ttl_secs: u64) {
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

pub(super) fn mark_inbound_seen_with_metadata(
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
pub(super) fn unmark_refused_inventory(state: &mut InnerState, hashes: &[PulseHash]) {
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
    state.last_drop_reason = Some("inv_block_queue_full".into());
}

pub(super) fn mark_inbound_id_seen(state: &mut InnerState, id: String, now: u64) -> bool {
    mark_inbound_seen_with_metadata(state, id, None, None, None, MESSAGE_DEDUP_WINDOW_SECS, now)
}

pub(super) fn mark_inbound_block_seen(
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

pub(super) fn mark_inbound_tx_seen(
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

pub(super) fn admit_inbound_tx_rate(state: &mut InnerState, now: u64) -> bool {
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
pub(super) fn inbound_block_recently_seen(state: &InnerState, id: &str, now: u64) -> bool {
    state
        .inbound_seen_cache
        .get(id)
        .is_some_and(|entry| now.saturating_sub(entry.last_seen_unix) <= MESSAGE_DEDUP_WINDOW_SECS)
}

/// Whether the current unique-block budget window is exhausted, without
/// touching it. A window that has already elapsed is not exhausted: the next
/// admission would reset it.
pub(super) fn unique_block_budget_window_exhausted(state: &InnerState, now: u64) -> bool {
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
pub(super) fn admit_inbound_unique_block(state: &mut InnerState, now: u64) -> bool {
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
    state.last_drop_reason = Some("inbound_unique_block_budget_exhausted".into());
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MessageClass {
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

pub(super) fn classify_network_message(msg: &NetworkMessage) -> MessageClass {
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

pub(super) fn note_message_rate_limited(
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

pub(super) fn admit_peer_inbound_message(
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

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use pulsedag_p2p::messages::BlockHeaderAnnouncement;

#[cfg_attr(not(test), allow(dead_code))]
pub const DEFAULT_MAX_PENDING_BLOCK_REQUESTS: usize = 512;
#[cfg_attr(not(test), allow(dead_code))]
pub const DEFAULT_MAX_PENDING_BLOCK_REQUESTS_PER_PEER: usize = 128;
pub const DEFAULT_BLOCK_REQUEST_BACKOFF_SECS: u64 = 8;
pub const MAX_BLOCK_REQUEST_BACKOFF_SECS: u64 = 120;
/// Upper bound on dependency-source hints kept per peer.
pub const MAX_DEPENDENCY_SOURCE_HINTS_PER_PEER: usize = 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MissingParentRequestState {
    pub requested_from_peers: Vec<String>,
    pub not_found_from_peers: Vec<String>,
    pub contacted_peers: Vec<String>,
    pub requests: Vec<MissingParentRequestRecord>,
    pub next_eligible_direct_peer: Option<String>,
    pub terminal_reason: Option<String>,
    pub last_request_unix: Option<u64>,
    pub retry_count: u64,
    pub terminal_unavailable_after_all_peers: bool,
    pub terminal_generation: u64,
    pub terminal_at_unix: Option<u64>,
    pub terminal_peer_set_digest: Option<String>,
    pub reopened_total: u64,
    pub reopen_reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MissingParentRequestRecord {
    pub request_id: String,
    pub requested_peer_id: String,
    pub block_hash: String,
    pub sent_at: u64,
    pub response_at: Option<u64>,
    pub response_kind: Option<String>,
}

#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
struct PeerMissingParentHints {
    inventory: HashSet<String>,
    tip_ancestry: HashSet<String>,
    selected_tip: Option<String>,
    best_height: Option<u64>,
    blue_score: Option<u64>,
    successful_blockdata_responses: u64,
    not_found_responses: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerSyncHintsSnapshot {
    pub peer: String,
    pub best_height: Option<u64>,
    pub selected_tip: Option<String>,
    pub blue_score: Option<u64>,
    pub known_inventory: usize,
    pub missing_parent_usefulness: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BlockRequestPeerRetryOutcome {
    pub retry: bool,
    pub peer: Option<String>,
    pub all_peers_exhausted: bool,
}

#[derive(Debug, Clone)]
pub struct PendingBlockRequest {
    pub first_requested_at_unix: u64,
    pub last_requested_at_unix: u64,
    pub retry_count: u8,
    pub peer: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BlockRequestTimeouts {
    pub retryable: Vec<String>,
    pub expired: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FetchSchedule {
    pub ready: Vec<String>,
    pub deferred: Vec<String>,
    pub duplicate_suppressed: usize,
    pub queued: usize,
    pub dropped: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GetBlockRequestReadiness {
    Requestable,
    AlreadyPending,
    RateLimited,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FetchBackpressureCounters {
    pub suppressed: u64,
    pub queued: u64,
    pub dropped: u64,
}

#[derive(Debug, Clone)]
struct RequestBackoff {
    retry_after_unix: u64,
    failures: u8,
}

/// Releases a p2p generic GetBlock registration `(hash, id)`.
pub type RegistrationRelease = Arc<dyn Fn(&str, u64) + Send + Sync>;

#[derive(Clone)]
struct RegistrationReleaseSink(RegistrationRelease);

impl std::fmt::Debug for RegistrationReleaseSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RegistrationReleaseSink")
    }
}

/// Upper bound on ended dependency registrations awaiting release; matches
/// the p2p registration table size.
pub const MAX_ENDED_DEPENDENCY_REGISTRATIONS: usize = 1024;

#[derive(Debug, Clone)]
pub struct BlockRequestTracker {
    pub pending: HashMap<String, PendingBlockRequest>,
    pub timeout_secs: u64,
    pub retry_limit: u8,
    pub max_pending: usize,
    pub max_pending_per_peer: usize,
    known_headers: BTreeMap<String, BlockHeaderAnnouncement>,
    deferred_by_missing_parent: HashMap<String, HashSet<String>>,
    backpressure_suppressed: u64,
    fetch_queued: u64,
    fetch_dropped: u64,
    backoff_by_hash: HashMap<String, RequestBackoff>,
    not_found_by_hash: HashMap<String, HashSet<String>>,
    timed_out_by_hash: HashMap<String, HashSet<String>>,
    requested_by_hash: HashMap<String, HashSet<String>>,
    request_state_by_hash: HashMap<String, MissingParentRequestState>,
    peer_hints: HashMap<String, PeerMissingParentHints>,
    exhausted_hashes: HashSet<String>,
    next_peer_index: usize,
    request_sequence: u64,
    request_records_by_hash: HashMap<String, Vec<MissingParentRequestRecord>>,
    peer_inventory_generation: u64,
    exhausted_generation_by_hash: HashMap<String, u64>,
    reopened_total_by_hash: HashMap<String, u64>,
    reopen_reason_by_hash: HashMap<String, String>,
    terminal_at_unix_by_hash: HashMap<String, u64>,
    /// p2p GetBlock registration id of each pending dependency request.
    /// Keys are always pending hashes, so this is bounded by `max_pending`.
    dependency_registrations: HashMap<String, u64>,
    /// Called synchronously when a dependency request ends, so its
    /// registration is retired before any later reopen or answer.
    registration_release: Option<RegistrationReleaseSink>,
    /// Without a release sink: registrations whose request ended since the
    /// last `take_ended_registrations`. Bounded by
    /// `MAX_ENDED_DEPENDENCY_REGISTRATIONS`.
    ended_registrations: BTreeSet<(String, u64)>,
    ended_registrations_dropped: u64,
}

impl BlockRequestTracker {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(timeout_secs: u64, retry_limit: u8) -> Self {
        Self::with_limit(
            timeout_secs,
            retry_limit,
            DEFAULT_MAX_PENDING_BLOCK_REQUESTS,
        )
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_limit(timeout_secs: u64, retry_limit: u8, max_pending: usize) -> Self {
        Self::with_limits(
            timeout_secs,
            retry_limit,
            max_pending,
            DEFAULT_MAX_PENDING_BLOCK_REQUESTS_PER_PEER,
        )
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_max_pending(timeout_secs: u64, retry_limit: u8, max_pending: usize) -> Self {
        Self::with_limit(timeout_secs, retry_limit, max_pending)
    }

    pub fn with_limits(
        timeout_secs: u64,
        retry_limit: u8,
        max_pending: usize,
        max_pending_per_peer: usize,
    ) -> Self {
        Self {
            pending: HashMap::new(),
            timeout_secs,
            retry_limit,
            max_pending: max_pending.max(1),
            max_pending_per_peer: max_pending_per_peer.max(1),
            known_headers: BTreeMap::new(),
            deferred_by_missing_parent: HashMap::new(),
            backpressure_suppressed: 0,
            fetch_queued: 0,
            fetch_dropped: 0,
            backoff_by_hash: HashMap::new(),
            not_found_by_hash: HashMap::new(),
            timed_out_by_hash: HashMap::new(),
            requested_by_hash: HashMap::new(),
            request_state_by_hash: HashMap::new(),
            peer_hints: HashMap::new(),
            exhausted_hashes: HashSet::new(),
            next_peer_index: 0,
            request_sequence: 0,
            request_records_by_hash: HashMap::new(),
            peer_inventory_generation: 0,
            exhausted_generation_by_hash: HashMap::new(),
            reopened_total_by_hash: HashMap::new(),
            reopen_reason_by_hash: HashMap::new(),
            terminal_at_unix_by_hash: HashMap::new(),
            dependency_registrations: HashMap::new(),
            registration_release: None,
            ended_registrations: BTreeSet::new(),
            ended_registrations_dropped: 0,
        }
    }

    pub fn max_pending(&self) -> usize {
        self.max_pending
    }

    pub fn max_pending_per_peer(&self) -> usize {
        self.max_pending_per_peer
    }

    pub fn take_fetch_counters(&mut self) -> FetchBackpressureCounters {
        let counters = FetchBackpressureCounters {
            suppressed: self.backpressure_suppressed,
            queued: self.fetch_queued,
            dropped: self.fetch_dropped,
        };
        self.backpressure_suppressed = 0;
        self.fetch_queued = 0;
        self.fetch_dropped = 0;
        counters
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn take_backpressure_suppressed(&mut self) -> u64 {
        let suppressed = self.backpressure_suppressed;
        self.backpressure_suppressed = 0;
        suppressed
    }

    pub fn classify_getblock_for_peers<I, S>(
        &self,
        hash: &str,
        now_unix: u64,
        _peers: I,
    ) -> GetBlockRequestReadiness
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        if self.pending.contains_key(hash) {
            return GetBlockRequestReadiness::AlreadyPending;
        }
        if self
            .backoff_by_hash
            .get(hash)
            .map(|backoff| now_unix < backoff.retry_after_unix)
            .unwrap_or(false)
        {
            return GetBlockRequestReadiness::RateLimited;
        }
        if self.pending.len() >= self.max_pending {
            return GetBlockRequestReadiness::RateLimited;
        }
        GetBlockRequestReadiness::Requestable
    }

    pub fn should_issue_getblock(&mut self, hash: &str, now_unix: u64) -> bool {
        self.should_issue_getblock_for_peers(hash, now_unix, std::iter::empty::<String>())
    }

    pub fn should_issue_getblock_from_peer(
        &mut self,
        hash: &str,
        now_unix: u64,
        peer: &str,
    ) -> bool {
        if self.exhausted_hashes.contains(hash) {
            self.backpressure_suppressed = self.backpressure_suppressed.saturating_add(1);
            return false;
        }
        if self.is_backing_off(hash, now_unix) {
            self.backpressure_suppressed = self.backpressure_suppressed.saturating_add(1);
            return false;
        }
        if self.pending.contains_key(hash) || self.pending.len() >= self.max_pending {
            self.backpressure_suppressed = self.backpressure_suppressed.saturating_add(1);
            return false;
        }
        if self
            .not_found_by_hash
            .get(hash)
            .is_some_and(|failed| failed.contains(peer))
            || self
                .timed_out_by_hash
                .get(hash)
                .is_some_and(|failed| failed.contains(peer))
        {
            self.backpressure_suppressed = self.backpressure_suppressed.saturating_add(1);
            return false;
        }
        let peer_inflight = self
            .pending
            .values()
            .filter(|request| request.peer.as_deref() == Some(peer))
            .count();
        if peer_inflight >= self.max_pending_per_peer {
            self.backpressure_suppressed = self.backpressure_suppressed.saturating_add(1);
            return false;
        }

        self.record_missing_parent_request(hash, Some(peer), now_unix);
        self.pending.insert(
            hash.to_string(),
            PendingBlockRequest {
                first_requested_at_unix: now_unix,
                last_requested_at_unix: now_unix,
                retry_count: 0,
                peer: Some(peer.to_string()),
            },
        );
        self.backoff_by_hash.remove(hash);
        self.fetch_queued = self.fetch_queued.saturating_add(1);
        true
    }

    pub fn promote_getblock_to_peer(&mut self, hash: &str, now_unix: u64, peer: &str) -> bool {
        if self.exhausted_hashes.contains(hash) || self.is_backing_off(hash, now_unix) {
            self.backpressure_suppressed = self.backpressure_suppressed.saturating_add(1);
            return false;
        }
        if self
            .not_found_by_hash
            .get(hash)
            .is_some_and(|failed| failed.contains(peer))
            || self
                .timed_out_by_hash
                .get(hash)
                .is_some_and(|failed| failed.contains(peer))
        {
            self.backpressure_suppressed = self.backpressure_suppressed.saturating_add(1);
            return false;
        }

        let previous = self.pending.remove(hash);
        let peer_inflight = self
            .pending
            .values()
            .filter(|request| request.peer.as_deref() == Some(peer))
            .count();
        if self.pending.len() >= self.max_pending || peer_inflight >= self.max_pending_per_peer {
            if let Some(previous) = previous {
                self.pending.insert(hash.to_string(), previous);
            }
            self.backpressure_suppressed = self.backpressure_suppressed.saturating_add(1);
            return false;
        }

        self.record_missing_parent_request(hash, Some(peer), now_unix);
        self.pending.insert(
            hash.to_string(),
            PendingBlockRequest {
                first_requested_at_unix: previous
                    .as_ref()
                    .map(|request| request.first_requested_at_unix)
                    .unwrap_or(now_unix),
                last_requested_at_unix: now_unix,
                retry_count: previous
                    .as_ref()
                    .map(|request| request.retry_count)
                    .unwrap_or(0),
                peer: Some(peer.to_string()),
            },
        );
        self.backoff_by_hash.remove(hash);
        self.fetch_queued = self.fetch_queued.saturating_add(1);
        true
    }

    pub fn should_issue_getblock_for_peers<I, S>(
        &mut self,
        hash: &str,
        now_unix: u64,
        peers: I,
    ) -> bool
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let peers = peers.into_iter().map(Into::into).collect::<Vec<_>>();
        if self.exhausted_hashes.contains(hash) {
            self.backpressure_suppressed = self.backpressure_suppressed.saturating_add(1);
            return false;
        }

        if self.is_backing_off(hash, now_unix) {
            self.backpressure_suppressed = self.backpressure_suppressed.saturating_add(1);
            return false;
        }

        if let Some(req) = self.pending.get_mut(hash) {
            if now_unix.saturating_sub(req.last_requested_at_unix)
                < Self::retry_backoff_secs(self.timeout_secs, req.retry_count)
            {
                self.backpressure_suppressed = self.backpressure_suppressed.saturating_add(1);
                return false;
            }
            if req.retry_count >= self.retry_limit {
                self.note_request_dropped(hash, now_unix);
                return false;
            }
            req.retry_count = req.retry_count.saturating_add(1);
            req.last_requested_at_unix = now_unix;
            self.fetch_queued = self.fetch_queued.saturating_add(1);
            return true;
        }

        if self.pending.len() >= self.max_pending {
            self.backpressure_suppressed = self.backpressure_suppressed.saturating_add(1);
            return false;
        }

        let peer = self.select_available_peer_for_hash(hash, &peers);
        if !peers.is_empty() && peer.is_none() {
            // The request_block API is not peer-addressed at this layer. When all
            // visible peers have reached their accounting cap but global capacity
            // remains, keep orphan-root recovery moving with an unassigned request
            // instead of suppressing the fetch entirely. The global max_pending cap
            // still bounds total in-flight work.
            self.backpressure_suppressed = self.backpressure_suppressed.saturating_add(1);
        }
        self.record_missing_parent_request(hash, peer.as_deref(), now_unix);
        self.pending.insert(
            hash.to_string(),
            PendingBlockRequest {
                first_requested_at_unix: now_unix,
                last_requested_at_unix: now_unix,
                retry_count: 0,
                peer,
            },
        );
        self.backoff_by_hash.remove(hash);
        self.fetch_queued = self.fetch_queued.saturating_add(1);
        true
    }

    fn record_missing_parent_request(&mut self, hash: &str, peer: Option<&str>, now_unix: u64) {
        let state = self
            .request_state_by_hash
            .entry(hash.to_string())
            .or_default();
        state.last_request_unix = Some(now_unix);
        state.retry_count = state.retry_count.saturating_add(1);
        state.terminal_unavailable_after_all_peers = false;
        if let Some(peer) = peer {
            self.requested_by_hash
                .entry(hash.to_string())
                .or_default()
                .insert(peer.to_string());
            self.request_sequence = self.request_sequence.saturating_add(1);
            self.request_records_by_hash
                .entry(hash.to_string())
                .or_default()
                .push(MissingParentRequestRecord {
                    request_id: format!(
                        "missing-parent:{}:{}:{}",
                        hash, peer, self.request_sequence
                    ),
                    requested_peer_id: peer.to_string(),
                    block_hash: hash.to_string(),
                    sent_at: now_unix,
                    response_at: None,
                    response_kind: None,
                });
            if !state.requested_from_peers.iter().any(|p| p == peer) {
                state.requested_from_peers.push(peer.to_string());
                state.requested_from_peers.sort();
            }
        }
    }

    #[allow(dead_code)]
    pub fn missing_parent_request_state(&self, hash: &str) -> MissingParentRequestState {
        let mut state = self
            .request_state_by_hash
            .get(hash)
            .cloned()
            .unwrap_or_default();
        state.requested_from_peers = self
            .requested_by_hash
            .get(hash)
            .map(|p| {
                let mut v = p.iter().cloned().collect::<Vec<_>>();
                v.sort();
                v
            })
            .unwrap_or(state.requested_from_peers);
        state.not_found_from_peers = self.not_found_peers(hash);
        state.contacted_peers = state.requested_from_peers.clone();
        state.requests = self
            .request_records_by_hash
            .get(hash)
            .cloned()
            .unwrap_or_default();
        state.terminal_unavailable_after_all_peers = self.exhausted_hashes.contains(hash);
        state.terminal_generation = self
            .exhausted_generation_by_hash
            .get(hash)
            .copied()
            .unwrap_or_default();
        state.terminal_at_unix = self.terminal_at_unix_by_hash.get(hash).copied();
        state.terminal_peer_set_digest = state
            .terminal_generation
            .ne(&0)
            .then(|| format!("peer_inventory_generation:{}", state.terminal_generation));
        state.reopened_total = self
            .reopened_total_by_hash
            .get(hash)
            .copied()
            .unwrap_or_default();
        state.reopen_reason = self.reopen_reason_by_hash.get(hash).cloned();
        state.terminal_reason = state
            .terminal_unavailable_after_all_peers
            .then(|| "all_direct_request_capable_peers_exhausted".to_string());
        state
    }

    #[allow(dead_code)]
    pub fn note_peer_inventory<I, S>(&mut self, peer: impl Into<String>, hashes: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let hints = self.peer_hints.entry(peer.into()).or_default();
        let mut changed_hashes = Vec::new();
        let hashes = hashes.into_iter().map(Into::into).collect::<Vec<String>>();
        for hash in &hashes {
            if hints.inventory.insert(hash.clone()) {
                changed_hashes.push(hash.clone());
            }
        }
        if !changed_hashes.is_empty() {
            self.peer_inventory_generation = self.peer_inventory_generation.saturating_add(1);
        }
        for hash in changed_hashes {
            self.reopen_exhausted_hash(&hash, "peer_inventory_advertised_hash");
        }
    }

    pub fn note_selected_header_availability<I, S>(&mut self, peer: impl Into<String>, hashes: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let peer = peer.into();
        let hashes = hashes.into_iter().map(Into::into).collect::<Vec<String>>();
        if hashes.is_empty() {
            return;
        }

        let hints = self.peer_hints.entry(peer.clone()).or_default();
        let mut inventory_changed = false;
        for hash in &hashes {
            inventory_changed |= hints.inventory.insert(hash.clone());
        }
        if inventory_changed {
            self.peer_inventory_generation = self.peer_inventory_generation.saturating_add(1);
        }

        for hash in hashes {
            if self.reopen_exhausted_hash(&hash, "selected_header_peer_availability") {
                continue;
            }

            let remove_not_found_entry =
                self.not_found_by_hash.get_mut(&hash).is_some_and(|failed| {
                    failed.remove(&peer);
                    failed.is_empty()
                });
            if remove_not_found_entry {
                self.not_found_by_hash.remove(&hash);
            }

            let remove_timeout_entry =
                self.timed_out_by_hash.get_mut(&hash).is_some_and(|failed| {
                    failed.remove(&peer);
                    failed.is_empty()
                });
            if remove_timeout_entry {
                self.timed_out_by_hash.remove(&hash);
            }

            // A fresh, validated selected-header page from this direct peer is
            // newer availability evidence than a generic retry backoff.
            self.backoff_by_hash.remove(&hash);
        }
    }

    pub fn note_selected_parent_references<I, S>(&mut self, peer: impl Into<String>, hashes: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let peer = peer.into();
        for hash in hashes.into_iter().map(Into::into) {
            if self.reopen_exhausted_hash(&hash, "selected_block_parent_reference") {
                continue;
            }

            let remove_not_found_entry =
                self.not_found_by_hash.get_mut(&hash).is_some_and(|failed| {
                    failed.remove(&peer);
                    failed.is_empty()
                });
            if remove_not_found_entry {
                self.not_found_by_hash.remove(&hash);
            }

            let remove_timeout_entry =
                self.timed_out_by_hash.get_mut(&hash).is_some_and(|failed| {
                    failed.remove(&peer);
                    failed.is_empty()
                });
            if remove_timeout_entry {
                self.timed_out_by_hash.remove(&hash);
            }

            // A fresh validated child fetched from this peer is newer ancestry
            // evidence than stale failure/backoff state for its referenced parent.
            self.backoff_by_hash.remove(&hash);
        }
    }

    pub fn note_peer_set_changed(&mut self) -> usize {
        self.peer_inventory_generation = self.peer_inventory_generation.saturating_add(1);
        let exhausted = self.exhausted_hashes.iter().cloned().collect::<Vec<_>>();
        exhausted
            .iter()
            .filter(|hash| self.reopen_exhausted_hash(hash, "peer_set_changed"))
            .count()
    }

    #[allow(dead_code)]
    pub fn note_quiescence_recovery_window<I, S>(&mut self, hashes: I) -> usize
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.peer_inventory_generation = self.peer_inventory_generation.saturating_add(1);
        hashes
            .into_iter()
            .map(Into::into)
            .filter(|hash: &String| self.reopen_exhausted_hash(hash, "quiescence_recovery_window"))
            .count()
    }

    #[allow(dead_code)]
    pub fn note_peer_tip_ancestry<I, S>(
        &mut self,
        peer: impl Into<String>,
        selected_tip: Option<String>,
        best_height: u64,
        ancestry: I,
    ) where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let hints = self.peer_hints.entry(peer.into()).or_default();
        hints.selected_tip = selected_tip;
        hints.best_height = Some(best_height);
        hints
            .tip_ancestry
            .extend(ancestry.into_iter().map(Into::into));
        let ancestry = hints.tip_ancestry.clone();
        for hash in ancestry {
            self.reopen_exhausted_hash(&hash, "peer_tip_ancestry_references_hash");
        }
    }

    #[allow(dead_code)]
    pub fn note_peer_sync_state(
        &mut self,
        peer: impl Into<String>,
        best_height: u64,
        selected_tip: Option<String>,
        blue_score: u64,
    ) {
        let hints = self.peer_hints.entry(peer.into()).or_default();
        let old_tip = hints.selected_tip.clone();
        hints.best_height = Some(best_height);
        hints.selected_tip = selected_tip;
        hints.blue_score = Some(blue_score);
        if old_tip != hints.selected_tip {
            self.peer_inventory_generation = self.peer_inventory_generation.saturating_add(1);
            if let Some(tip) = hints.selected_tip.clone() {
                self.reopen_exhausted_hash(&tip, "selected_chain_frontier_references_hash");
            }
        }
    }

    fn reopen_exhausted_hash(&mut self, hash: &str, reason: &str) -> bool {
        if !self.exhausted_hashes.remove(hash) {
            return false;
        }
        self.backoff_by_hash.remove(hash);
        self.not_found_by_hash.remove(hash);
        self.timed_out_by_hash.remove(hash);
        self.exhausted_generation_by_hash.remove(hash);
        let total = self
            .reopened_total_by_hash
            .entry(hash.to_string())
            .or_default();
        *total = total.saturating_add(1);
        self.reopen_reason_by_hash
            .insert(hash.to_string(), reason.to_string());
        if let Some(state) = self.request_state_by_hash.get_mut(hash) {
            state.terminal_unavailable_after_all_peers = false;
            state.reopened_total = *total;
            state.reopen_reason = Some(reason.to_string());
        }
        true
    }

    #[allow(dead_code)]
    pub fn peer_sync_hints(&self) -> Vec<PeerSyncHintsSnapshot> {
        let mut snapshots = self
            .peer_hints
            .iter()
            .map(|(peer, hints)| PeerSyncHintsSnapshot {
                peer: peer.clone(),
                best_height: hints.best_height,
                selected_tip: hints.selected_tip.clone(),
                blue_score: hints.blue_score,
                known_inventory: hints.inventory.len(),
                missing_parent_usefulness: (hints.successful_blockdata_responses as i64 * 10)
                    - (hints.not_found_responses as i64 * 5),
            })
            .collect::<Vec<_>>();
        snapshots.sort_by(|a, b| a.peer.cmp(&b.peer));
        snapshots
    }

    /// Remember that `peer` delivered a block that references `hash` as a
    /// parent, so it is asked first when a request for `hash` is retried.
    /// Unlike `note_peer_inventory` this never reopens an exhausted hash:
    /// a sender cannot force new requests by repeating children. Bounded
    /// per peer; cleared when the hash resolves.
    pub fn note_dependency_source(&mut self, peer: impl Into<String>, hash: &str) {
        let hints = self.peer_hints.entry(peer.into()).or_default();
        if hints.inventory.len() < MAX_DEPENDENCY_SOURCE_HINTS_PER_PEER {
            hints.inventory.insert(hash.to_string());
        }
    }

    #[allow(dead_code)]
    pub fn note_successful_blockdata_response(&mut self, peer: impl Into<String>, hash: &str) {
        let hints = self.peer_hints.entry(peer.into()).or_default();
        hints.successful_blockdata_responses =
            hints.successful_blockdata_responses.saturating_add(1);
        hints.inventory.insert(hash.to_string());
        self.resolve(hash);
    }

    fn eligible_peers_for_hash(&self, hash: &str, peers: &[String]) -> Vec<(String, i64)> {
        let mut scored = peers
            .iter()
            .map(|peer| {
                let score = self
                    .peer_hints
                    .get(peer)
                    .map(|h| {
                        let mut score = 0i64;
                        if h.inventory.contains(hash) {
                            score += 100;
                        }
                        if h.tip_ancestry.contains(hash) {
                            score += 80;
                        }
                        if h.best_height.unwrap_or(0) > 0 {
                            score += 10;
                        }
                        score += (h.blue_score.unwrap_or(0) as i64).min(20);
                        score += (h.successful_blockdata_responses as i64).min(20);
                        score -= ((h.not_found_responses as i64) * 5).min(40);
                        score
                    })
                    .unwrap_or(0);
                (peer.clone(), score)
            })
            .collect::<Vec<_>>();
        // Hints only order the candidates. Dropping peers without a hint
        // would let one hinted peer that times out exhaust the hash while
        // other connected peers were never asked.
        scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        scored
    }

    fn retry_backoff_secs(timeout_secs: u64, retry_count: u8) -> u64 {
        let shift = retry_count.min(6) as u32;
        timeout_secs
            .saturating_mul(1u64 << shift)
            .clamp(timeout_secs.max(1), MAX_BLOCK_REQUEST_BACKOFF_SECS)
    }

    fn is_backing_off(&mut self, hash: &str, now_unix: u64) -> bool {
        match self.backoff_by_hash.get(hash) {
            Some(backoff) if now_unix < backoff.retry_after_unix => true,
            Some(_) => {
                self.backoff_by_hash.remove(hash);
                false
            }
            None => false,
        }
    }

    fn select_available_peer_for_hash(&mut self, hash: &str, peers: &[String]) -> Option<String> {
        if peers.is_empty() {
            return None;
        }
        let peers = self.eligible_peers_for_hash(hash, peers);
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for req in self.pending.values() {
            if let Some(peer) = req.peer.as_deref() {
                *counts.entry(peer).or_default() += 1;
            }
        }
        let not_found = self.not_found_by_hash.get(hash);
        let timed_out = self.timed_out_by_hash.get(hash);
        // Peers are tried by score tier, best first; round-robin applies only
        // among peers of equal score, so a shared cursor advanced by another
        // hash can never skip a better-hinted peer for this one.
        let mut tier_start = 0;
        while tier_start < peers.len() {
            let score = peers[tier_start].1;
            let tier_len = peers[tier_start..]
                .iter()
                .take_while(|(_, s)| *s == score)
                .count();
            let tier = &peers[tier_start..tier_start + tier_len];
            for offset in 0..tier_len {
                let idx = (self.next_peer_index + offset) % tier_len;
                let peer = &tier[idx].0;
                if not_found.is_some_and(|failed| failed.contains(peer))
                    || timed_out.is_some_and(|failed| failed.contains(peer))
                {
                    continue;
                }
                if counts.get(peer.as_str()).copied().unwrap_or(0) < self.max_pending_per_peer {
                    self.next_peer_index = idx.wrapping_add(1);
                    return Some(peer.clone());
                }
            }
            tier_start += tier_len;
        }
        None
    }

    fn note_request_dropped(&mut self, hash: &str, now_unix: u64) {
        let failures = self
            .backoff_by_hash
            .get(hash)
            .map(|backoff| backoff.failures.saturating_add(1))
            .unwrap_or(1);
        let delay = DEFAULT_BLOCK_REQUEST_BACKOFF_SECS
            .saturating_mul(1u64 << failures.min(6))
            .min(MAX_BLOCK_REQUEST_BACKOFF_SECS);
        self.backoff_by_hash.insert(
            hash.to_string(),
            RequestBackoff {
                retry_after_unix: now_unix.saturating_add(delay),
                failures,
            },
        );
        self.fetch_dropped = self.fetch_dropped.saturating_add(1);
        self.backpressure_suppressed = self.backpressure_suppressed.saturating_add(1);
    }

    pub fn should_accept_not_found_from_peer(&self, hash: &str, peer: Option<&str>) -> bool {
        let Some(pending) = self.pending.get(hash) else {
            return false;
        };
        match pending.peer.as_deref() {
            Some(expected_peer) => peer == Some(expected_peer),
            None => true,
        }
    }

    pub fn note_not_found<I, S>(
        &mut self,
        hash: &str,
        now_unix: u64,
        peers: I,
    ) -> BlockRequestPeerRetryOutcome
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let previous_peer = self.pending.remove(hash).and_then(|req| req.peer);
        if let Some(peer) = previous_peer {
            let hints = self.peer_hints.entry(peer.clone()).or_default();
            hints.not_found_responses = hints.not_found_responses.saturating_add(1);
            self.not_found_by_hash
                .entry(hash.to_string())
                .or_default()
                .insert(peer.clone());
            if let Some(record) = self
                .request_records_by_hash
                .get_mut(hash)
                .and_then(|records| {
                    records.iter_mut().rev().find(|record| {
                        record.requested_peer_id == peer && record.response_kind.is_none()
                    })
                })
            {
                record.response_at = Some(now_unix);
                record.response_kind = Some("not_found".to_string());
            }
            let state = self
                .request_state_by_hash
                .entry(hash.to_string())
                .or_default();
            if !state.not_found_from_peers.iter().any(|p| p == &peer) {
                state.not_found_from_peers.push(peer);
                state.not_found_from_peers.sort();
            }
        }
        self.retry_after_peer_failure(hash, now_unix, peers)
    }

    pub fn retry_after_timeout<I, S>(
        &mut self,
        hash: &str,
        now_unix: u64,
        peers: I,
    ) -> BlockRequestPeerRetryOutcome
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        if let Some(peer) = self.pending.get(hash).and_then(|req| req.peer.clone()) {
            self.timed_out_by_hash
                .entry(hash.to_string())
                .or_default()
                .insert(peer.clone());
            if let Some(record) = self
                .request_records_by_hash
                .get_mut(hash)
                .and_then(|records| {
                    records.iter_mut().rev().find(|record| {
                        record.requested_peer_id == peer && record.response_kind.is_none()
                    })
                })
            {
                record.response_at = Some(now_unix);
                record.response_kind = Some("timeout".to_string());
            }
        }
        self.pending.remove(hash);
        self.retry_after_peer_failure(hash, now_unix, peers)
    }

    fn retry_after_peer_failure<I, S>(
        &mut self,
        hash: &str,
        now_unix: u64,
        peers: I,
    ) -> BlockRequestPeerRetryOutcome
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let outcome = self.retry_after_peer_failure_inner(hash, now_unix, peers);
        if !outcome.retry {
            self.end_dependency_registration(hash);
        }
        outcome
    }

    fn retry_after_peer_failure_inner<I, S>(
        &mut self,
        hash: &str,
        now_unix: u64,
        peers: I,
    ) -> BlockRequestPeerRetryOutcome
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let peers = peers.into_iter().map(Into::into).collect::<Vec<_>>();
        if peers.is_empty() {
            self.note_request_dropped(hash, now_unix);
            return BlockRequestPeerRetryOutcome {
                retry: false,
                peer: None,
                all_peers_exhausted: false,
            };
        }
        if self.pending.len() >= self.max_pending {
            self.backpressure_suppressed = self.backpressure_suppressed.saturating_add(1);
            return BlockRequestPeerRetryOutcome {
                retry: false,
                peer: None,
                all_peers_exhausted: false,
            };
        }
        let peer = self.select_available_peer_for_hash(hash, &peers);
        if let Some(peer) = peer {
            self.record_missing_parent_request(hash, Some(&peer), now_unix);
            self.pending.insert(
                hash.to_string(),
                PendingBlockRequest {
                    first_requested_at_unix: now_unix,
                    last_requested_at_unix: now_unix,
                    retry_count: 0,
                    peer: Some(peer.clone()),
                },
            );
            self.backoff_by_hash.remove(hash);
            self.fetch_queued = self.fetch_queued.saturating_add(1);
            return BlockRequestPeerRetryOutcome {
                retry: true,
                peer: Some(peer),
                all_peers_exhausted: false,
            };
        }
        let newly_exhausted = self.exhausted_hashes.insert(hash.to_string());
        self.exhausted_generation_by_hash
            .insert(hash.to_string(), self.peer_inventory_generation);
        self.terminal_at_unix_by_hash
            .insert(hash.to_string(), now_unix);
        self.request_state_by_hash
            .entry(hash.to_string())
            .or_default()
            .terminal_unavailable_after_all_peers = true;
        if newly_exhausted {
            self.note_request_dropped(hash, now_unix);
        } else {
            self.backpressure_suppressed = self.backpressure_suppressed.saturating_add(1);
        }
        BlockRequestPeerRetryOutcome {
            retry: false,
            peer: None,
            all_peers_exhausted: true,
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_all_peers_exhausted(&self, hash: &str) -> bool {
        self.exhausted_hashes.contains(hash)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn not_found_peers(&self, hash: &str) -> Vec<String> {
        let mut peers = self
            .not_found_by_hash
            .get(hash)
            .map(|peers| peers.iter().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        peers.sort();
        peers
    }

    pub fn has_not_found_peer(&self, hash: &str) -> bool {
        self.not_found_by_hash
            .get(hash)
            .map(|peers| !peers.is_empty())
            .unwrap_or(false)
    }

    pub fn has_timed_out_peer(&self, hash: &str) -> bool {
        self.timed_out_by_hash
            .get(hash)
            .map(|peers| !peers.is_empty())
            .unwrap_or(false)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn reset_backoff(&mut self, hash: &str) -> bool {
        self.backoff_by_hash.remove(hash).is_some()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn pending_capacity_remaining(&self) -> usize {
        self.max_pending.saturating_sub(self.pending.len())
    }

    pub fn note_headers(&mut self, headers: &[BlockHeaderAnnouncement]) {
        for header in headers {
            self.known_headers
                .insert(header.hash.clone(), header.clone());
        }
    }

    fn missing_parents(
        header: &BlockHeaderAnnouncement,
        known_blocks: &HashSet<String>,
    ) -> Vec<String> {
        header
            .header
            .parents
            .iter()
            .filter(|parent| !known_blocks.contains(*parent))
            .cloned()
            .collect()
    }

    fn remove_deferred_child(&mut self, child: &str) {
        self.deferred_by_missing_parent.retain(|_, children| {
            children.remove(child);
            !children.is_empty()
        });
    }

    fn track_deferred_child(&mut self, child: &str, missing_parents: &[String]) {
        self.remove_deferred_child(child);
        for parent in missing_parents {
            self.deferred_by_missing_parent
                .entry(parent.clone())
                .or_default()
                .insert(child.to_string());
        }
    }

    pub fn schedule_header_fetches(
        &mut self,
        headers: &[BlockHeaderAnnouncement],
        known_blocks: &HashSet<String>,
        now_unix: u64,
    ) -> FetchSchedule {
        self.note_headers(headers);
        let mut schedule = FetchSchedule::default();
        for header in headers {
            if known_blocks.contains(&header.hash) {
                schedule.duplicate_suppressed = schedule.duplicate_suppressed.saturating_add(1);
                continue;
            }
            let missing_parents = Self::missing_parents(header, known_blocks);
            if !missing_parents.is_empty() {
                self.track_deferred_child(&header.hash, &missing_parents);
                schedule.deferred.push(header.hash.clone());
                for parent in missing_parents {
                    if self.known_headers.contains_key(&parent) {
                        continue;
                    }
                    if self.should_issue_getblock(&parent, now_unix) {
                        schedule.ready.push(parent);
                    } else {
                        schedule.duplicate_suppressed =
                            schedule.duplicate_suppressed.saturating_add(1);
                    }
                }
                continue;
            }
            self.remove_deferred_child(&header.hash);
            if self.should_issue_getblock(&header.hash, now_unix) {
                schedule.ready.push(header.hash.clone());
            } else {
                schedule.duplicate_suppressed = schedule.duplicate_suppressed.saturating_add(1);
            }
        }
        schedule
    }

    pub fn unblock_after_resolve(
        &mut self,
        hash: &str,
        known_blocks: &HashSet<String>,
        now_unix: u64,
    ) -> FetchSchedule {
        let mut schedule = FetchSchedule::default();
        let children = self
            .deferred_by_missing_parent
            .remove(hash)
            .unwrap_or_default()
            .into_iter()
            .collect::<Vec<_>>();
        for child in children {
            let Some(header) = self.known_headers.get(&child).cloned() else {
                continue;
            };
            let missing_parents = Self::missing_parents(&header, known_blocks);
            if !missing_parents.is_empty() {
                self.track_deferred_child(&child, &missing_parents);
                schedule.deferred.push(child);
            } else if self.should_issue_getblock(&child, now_unix) {
                self.remove_deferred_child(&child);
                schedule.ready.push(child);
            } else {
                self.remove_deferred_child(&child);
                schedule.duplicate_suppressed = schedule.duplicate_suppressed.saturating_add(1);
            }
        }
        schedule
    }

    pub fn resolve(&mut self, hash: &str) {
        self.end_dependency_registration(hash);
        self.pending.remove(hash);
        self.backoff_by_hash.remove(hash);
        self.not_found_by_hash.remove(hash);
        self.timed_out_by_hash.remove(hash);
        self.requested_by_hash.remove(hash);
        self.request_state_by_hash.remove(hash);
        self.exhausted_hashes.remove(hash);
        for hints in self.peer_hints.values_mut() {
            hints.inventory.remove(hash);
        }
    }

    /// Remember the p2p registration id of a dependency request that was
    /// just sent. Only pending requests are tracked; a newer id for the same
    /// hash replaces the old one, which the refresh already superseded.
    pub fn note_dependency_registration(&mut self, hash: &str, id: u64) {
        if self.pending.contains_key(hash) {
            self.dependency_registrations.insert(hash.to_string(), id);
        }
    }

    /// Release ended dependency registrations synchronously, inside the
    /// call that ends the request: the registration is gone before the
    /// caller can reopen the hash or dispatch another answer.
    pub fn set_registration_release(&mut self, release: RegistrationRelease) {
        self.registration_release = Some(RegistrationReleaseSink(release));
    }

    fn end_dependency_registration(&mut self, hash: &str) {
        let Some(id) = self.dependency_registrations.remove(hash) else {
            return;
        };
        if let Some(release) = &self.registration_release {
            (release.0)(hash, id);
            return;
        }
        if self.ended_registrations.len() < MAX_ENDED_DEPENDENCY_REGISTRATIONS {
            self.ended_registrations.insert((hash.to_string(), id));
        } else {
            // The registration TTL in p2p is the backstop.
            self.ended_registrations_dropped = self.ended_registrations_dropped.saturating_add(1);
        }
    }

    /// Registrations whose dependency request ended since the last call,
    /// each reported once. Releasing them is safe even if the hash was
    /// requested again: a newer registration has a different id.
    pub fn take_ended_registrations(&mut self) -> Vec<(String, u64)> {
        std::mem::take(&mut self.ended_registrations)
            .into_iter()
            .collect()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn ended_registrations_dropped(&self) -> u64 {
        self.ended_registrations_dropped
    }

    pub fn pending_hashes(&self) -> Vec<String> {
        let mut hashes = self.pending.keys().cloned().collect::<Vec<_>>();
        hashes.sort();
        hashes
    }

    pub fn inflight_by_peer(&self) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        for req in self.pending.values() {
            if let Some(peer) = req.peer.as_deref() {
                *counts.entry(peer.to_string()).or_default() += 1;
            }
        }
        counts
    }

    pub fn oldest_pending_age_secs(&self, now_unix: u64) -> u64 {
        self.pending
            .values()
            .map(|req| now_unix.saturating_sub(req.first_requested_at_unix))
            .max()
            .unwrap_or(0)
    }

    pub fn collect_timeouts(&self, now_unix: u64) -> Vec<String> {
        self.pending
            .iter()
            .filter(|(_, req)| {
                now_unix.saturating_sub(req.last_requested_at_unix)
                    >= Self::retry_backoff_secs(self.timeout_secs, req.retry_count)
            })
            .map(|(hash, _)| hash.clone())
            .collect()
    }

    pub fn drain_timeouts(&mut self, now_unix: u64) -> BlockRequestTimeouts {
        let timed_out = self.collect_timeouts(now_unix);
        let mut result = BlockRequestTimeouts::default();
        for hash in timed_out {
            let Some(req) = self.pending.get_mut(&hash) else {
                continue;
            };
            if req.retry_count >= self.retry_limit {
                self.pending.remove(&hash);
                self.end_dependency_registration(&hash);
                result.expired.push(hash);
            } else {
                req.retry_count = req.retry_count.saturating_add(1);
                req.last_requested_at_unix = now_unix;
                result.retryable.push(hash);
            }
        }
        result.retryable.sort();
        result.expired.sort();
        result
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderFetchCandidate {
    pub hash: String,
    pub parents: Vec<String>,
    pub height: u64,
}

#[derive(Debug, Clone, Default)]
pub struct DependencyFetchPlan {
    pub requests: Vec<String>,
    pub deferred: Vec<String>,
    pub parent_first_requests: usize,
}

#[derive(Debug, Clone)]
pub struct DependencyAwareFetchScheduler {
    candidates: HashMap<String, HeaderFetchCandidate>,
    inventory: VecDeque<String>,
    queued: HashSet<String>,
    max_queue_depth: usize,
}

impl Default for DependencyAwareFetchScheduler {
    fn default() -> Self {
        Self::with_limit(512)
    }
}

impl DependencyAwareFetchScheduler {
    pub fn with_limit(max_queue_depth: usize) -> Self {
        Self {
            candidates: HashMap::new(),
            inventory: VecDeque::new(),
            queued: HashSet::new(),
            max_queue_depth: max_queue_depth.max(1),
        }
    }

    pub fn queue_depth(&self) -> usize {
        self.inventory.len()
    }

    pub fn queue_inventory<I, S>(&mut self, hashes: I) -> usize
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut added = 0usize;
        for hash in hashes {
            let hash = hash.into();
            if self.inventory.len() >= self.max_queue_depth {
                break;
            }
            if self.queued.insert(hash.clone()) {
                self.inventory.push_back(hash);
                added = added.saturating_add(1);
            }
        }
        added
    }

    pub fn queue_headers<I>(&mut self, headers: I) -> usize
    where
        I: IntoIterator<Item = HeaderFetchCandidate>,
    {
        let mut added = 0usize;
        let mut headers = headers.into_iter().collect::<Vec<_>>();
        headers.sort_by(|a, b| a.height.cmp(&b.height).then_with(|| a.hash.cmp(&b.hash)));
        for candidate in headers {
            let hash = candidate.hash.clone();
            if self.inventory.len() < self.max_queue_depth && self.queued.insert(hash.clone()) {
                self.inventory.push_back(hash.clone());
                added = added.saturating_add(1);
                self.candidates.insert(hash, candidate);
            }
        }
        added
    }

    pub fn next_requests(
        &mut self,
        known_blocks: &HashSet<String>,
        pending_blocks: &HashSet<String>,
        max: usize,
    ) -> DependencyFetchPlan {
        let mut plan = DependencyFetchPlan::default();
        if max == 0 {
            return plan;
        }
        let mut deferred = VecDeque::new();
        while let Some(hash) = self.inventory.pop_front() {
            if plan.requests.len() >= max {
                deferred.push_back(hash);
                continue;
            }
            if known_blocks.contains(&hash) || pending_blocks.contains(&hash) {
                self.queued.remove(&hash);
                continue;
            }
            let missing_parents = self
                .candidates
                .get(&hash)
                .map(|candidate| {
                    candidate
                        .parents
                        .iter()
                        .filter(|parent| {
                            !known_blocks.contains(*parent) && !pending_blocks.contains(*parent)
                        })
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if missing_parents.is_empty() {
                self.queued.remove(&hash);
                plan.requests.push(hash);
                continue;
            }
            for parent in missing_parents {
                if plan.requests.len() >= max {
                    break;
                }
                if self.queued.insert(parent.clone()) {
                    plan.parent_first_requests = plan.parent_first_requests.saturating_add(1);
                    plan.requests.push(parent);
                }
            }
            plan.deferred.push(hash.clone());
            deferred.push_back(hash);
        }
        self.inventory = deferred;
        plan
    }
}

#[cfg(test)]
#[allow(dead_code, unused_variables)]
mod tests {
    use super::{BlockRequestTracker, DependencyAwareFetchScheduler, HeaderFetchCandidate};
    use crate::GetBlockRequestReadiness;
    use pulsedag_core::types::BlockHeader;
    use pulsedag_p2p::messages::BlockHeaderAnnouncement;

    use std::collections::HashSet;

    fn header(hash: &str, parents: &[&str], height: u64) -> BlockHeaderAnnouncement {
        BlockHeaderAnnouncement {
            hash: hash.to_string(),
            header: BlockHeader {
                version: 1,
                parents: parents.iter().map(|parent| parent.to_string()).collect(),
                timestamp: 0,
                difficulty: 1,
                nonce: 0,
                merkle_root: "merkle".into(),
                state_root: "state".into(),
                blue_score: height,
                height,
            },
        }
    }

    /// Saturation recovery (#1807 CI): the broadcast for a missing parent
    /// goes unanswered, most connected peers are silent flooders, and only
    /// the peer that relayed the child holds the parent. The retry must go
    /// to that sender first instead of walking the silent peers.
    #[test]
    fn unanswered_dependency_broadcast_retries_the_child_sender_first() {
        let peers = || {
            ["flood-a", "flood-b", "flood-c", "holder", "miner"]
                .map(String::from)
                .to_vec()
        };
        let mut tracker = BlockRequestTracker::with_limits(8, 2, 64, 16);
        tracker.note_dependency_source("miner", "parent");
        assert!(tracker.should_issue_getblock("parent", 100));
        assert_eq!(tracker.pending["parent"].peer, None);

        let outcome = tracker.retry_after_timeout("parent", 108, peers());
        assert!(outcome.retry);
        assert_eq!(outcome.peer.as_deref(), Some("miner"));
        // The unassigned broadcast did not count as a failure of any peer.
        assert!(!tracker.has_timed_out_peer("parent"));
    }

    /// The round-robin cursor is shared across hashes; it must not skip the
    /// hinted sender of a second missing parent (Codex review on #1830).
    #[test]
    fn hinted_sender_is_chosen_for_every_parent_despite_round_robin() {
        let peers = || ["flood-a", "flood-b", "miner"].map(String::from).to_vec();
        let mut tracker = BlockRequestTracker::with_limits(8, 2, 64, 16);
        for parent in ["parent-1", "parent-2", "parent-3"] {
            tracker.note_dependency_source("miner", parent);
            assert!(tracker.should_issue_getblock(parent, 100));
            let outcome = tracker.retry_after_timeout(parent, 108, peers());
            assert_eq!(outcome.peer.as_deref(), Some("miner"), "{parent}");
        }
    }

    /// A hinted peer that fails must not exhaust a hash while other
    /// connected peers were never asked.
    #[test]
    fn failed_hinted_peer_falls_through_to_unhinted_peers() {
        let peers = || ["miner", "other"].map(String::from).to_vec();
        let mut tracker = BlockRequestTracker::with_limits(8, 2, 64, 16);
        tracker.note_dependency_source("miner", "parent");
        assert!(tracker.should_issue_getblock_from_peer("parent", 100, "miner"));

        let outcome = tracker.retry_after_timeout("parent", 108, peers());
        assert!(outcome.retry);
        assert_eq!(outcome.peer.as_deref(), Some("other"));
        assert!(!tracker.is_all_peers_exhausted("parent"));

        let outcome = tracker.retry_after_timeout("parent", 116, peers());
        assert!(!outcome.retry);
        assert!(outcome.all_peers_exhausted);
    }

    /// Dependency-source hints never reopen an exhausted hash (a sender
    /// cannot force requests by repeating children); a peer-set change does.
    #[test]
    fn exhausted_parent_reopens_on_peer_set_change_not_on_source_hint() {
        let peers = || ["flood-a"].map(String::from).to_vec();
        let mut tracker = BlockRequestTracker::with_limits(8, 2, 64, 16);
        assert!(tracker.should_issue_getblock_from_peer("parent", 100, "flood-a"));
        let outcome = tracker.retry_after_timeout("parent", 108, peers());
        assert!(outcome.all_peers_exhausted);

        tracker.note_dependency_source("flood-a", "parent");
        assert!(tracker.is_all_peers_exhausted("parent"));
        assert!(!tracker.should_issue_getblock("parent", 200));

        assert_eq!(tracker.note_peer_set_changed(), 1);
        assert!(!tracker.is_all_peers_exhausted("parent"));
        assert!(tracker.should_issue_getblock_from_peer("parent", 200, "miner"));
    }

    #[test]
    fn dependency_source_hints_are_bounded_and_cleared_on_resolve() {
        let mut tracker = BlockRequestTracker::with_limits(8, 2, 64, 16);
        for i in 0..(super::MAX_DEPENDENCY_SOURCE_HINTS_PER_PEER + 10) {
            tracker.note_dependency_source("peer", &format!("h{i}"));
        }
        assert_eq!(
            tracker.peer_hints["peer"].inventory.len(),
            super::MAX_DEPENDENCY_SOURCE_HINTS_PER_PEER
        );
        tracker.resolve("h0");
        assert!(!tracker.peer_hints["peer"].inventory.contains("h0"));
    }

    #[test]
    fn ended_registrations_cover_every_terminal_transition_once() {
        let peers = || ["peer-a".to_string()];
        // Each terminal transition is exercised on its own tracker, so a
        // registration is reported only because of the transition under test.
        let ended_after = |transition: &dyn Fn(&mut BlockRequestTracker)| {
            let mut tracker = BlockRequestTracker::with_limits(10, 1, 8, 8);
            assert!(tracker.should_issue_getblock_for_peers("h", 100, peers()));
            tracker.note_dependency_registration("h", 7);
            assert!(tracker.take_ended_registrations().is_empty());
            transition(&mut tracker);
            let ended = tracker.take_ended_registrations();
            // Drained once: empty until the next transition.
            assert!(tracker.take_ended_registrations().is_empty());
            ended
        };
        let h = vec![("h".to_string(), 7)];

        assert_eq!(ended_after(&|t| t.resolve("h")), h, "resolved");
        assert_eq!(
            ended_after(&|t| {
                // retry_limit 1: the first timeout retries, the second expires.
                assert!(t.drain_timeouts(110).expired.is_empty());
                assert_eq!(t.drain_timeouts(140).expired, vec!["h".to_string()]);
            }),
            h,
            "expired"
        );
        assert_eq!(
            ended_after(&|t| assert!(!t.note_not_found("h", 101, peers()).retry)),
            h,
            "all peers exhausted"
        );
        assert_eq!(
            ended_after(&|t| {
                assert!(
                    !t.note_not_found("h", 101, std::iter::empty::<String>())
                        .retry
                )
            }),
            h,
            "no peers left"
        );
        assert_eq!(
            ended_after(&|t| { assert!(!t.retry_after_timeout("h", 101, peers()).retry) }),
            h,
            "timed out on the only peer"
        );
        // A retry that is sent again keeps its registration (inherits it).
        assert!(ended_after(&|t| {
            assert!(t.note_not_found("h", 101, ["peer-a", "peer-b"]).retry)
        })
        .is_empty());
    }

    #[test]
    fn only_dependency_registrations_are_tracked_and_ended() {
        let mut tracker = BlockRequestTracker::with_limits(10, 2, 8, 8);
        let peers = || ["peer-a".to_string()];
        // High-volume resolves of blocks that were never requested, and
        // claim-only requests without a registration, leave nothing to
        // release.
        for i in 0..10_000 {
            tracker.resolve(&format!("applied-{i}"));
        }
        assert!(tracker.should_issue_getblock_for_peers("claim", 100, peers()));
        tracker.resolve("claim");
        // A registration noted for a hash that is not pending is ignored.
        tracker.note_dependency_registration("not-pending", 1);
        tracker.resolve("not-pending");
        assert!(tracker.take_ended_registrations().is_empty());

        // A genuine dependency registration is still released.
        assert!(tracker.should_issue_getblock_for_peers("dep", 100, peers()));
        tracker.note_dependency_registration("dep", 2);
        tracker.resolve("dep");
        assert_eq!(
            tracker.take_ended_registrations(),
            vec![("dep".to_string(), 2)]
        );
    }

    #[test]
    fn ended_registrations_keep_ownership_across_reopen() {
        let peers = || ["peer-a".to_string()];
        // dependency -> terminal -> claim-only reopen before the drain: the
        // ended registration is still reported, so its exemption is released.
        let mut tracker = BlockRequestTracker::with_limits(10, 2, 8, 8);
        assert!(tracker.should_issue_getblock_for_peers("h", 100, peers()));
        tracker.note_dependency_registration("h", 1);
        tracker.resolve("h");
        assert!(tracker.should_issue_getblock_for_peers("h", 101, peers()));
        assert_eq!(
            tracker.take_ended_registrations(),
            vec![("h".to_string(), 1)]
        );
        tracker.resolve("h");
        assert!(tracker.take_ended_registrations().is_empty());

        // dependency -> terminal -> new dependency before the drain: the old
        // id is reported (p2p ignores it, the new id differs) and the new
        // one is reported only when its own request ends.
        let mut tracker = BlockRequestTracker::with_limits(10, 2, 8, 8);
        assert!(tracker.should_issue_getblock_for_peers("h", 100, peers()));
        tracker.note_dependency_registration("h", 1);
        tracker.resolve("h");
        assert!(tracker.should_issue_getblock_for_peers("h", 101, peers()));
        tracker.note_dependency_registration("h", 2);
        assert_eq!(
            tracker.take_ended_registrations(),
            vec![("h".to_string(), 1)]
        );
        tracker.resolve("h");
        assert_eq!(
            tracker.take_ended_registrations(),
            vec![("h".to_string(), 2)]
        );
    }

    #[test]
    fn release_sink_retires_registration_inside_the_terminal_call() {
        use std::sync::{Arc, Mutex};
        let peers = || ["peer-a".to_string()];
        let released = Arc::new(Mutex::new(Vec::<(String, u64)>::new()));
        let mut tracker = BlockRequestTracker::with_limits(10, 1, 8, 8);
        let sink = released.clone();
        tracker.set_registration_release(Arc::new(move |hash: &str, id: u64| {
            sink.lock().unwrap().push((hash.to_string(), id));
        }));
        let released_now = || std::mem::take(&mut *released.lock().unwrap());

        // Each terminal transition retires the registration before it
        // returns, so nothing can reopen the hash or dispatch an answer
        // against it in between.
        assert!(tracker.should_issue_getblock_for_peers("h", 100, peers()));
        tracker.note_dependency_registration("h", 1);
        assert!(!tracker.note_not_found("h", 101, peers()).retry);
        assert_eq!(released_now(), vec![("h".to_string(), 1)]);

        // Clearing the exhausted state and reopening as claim-only owns
        // nothing, so neither step releases anything again.
        tracker.resolve("h");
        assert!(tracker.should_issue_getblock_for_peers("h", 200, ["peer-b"]));
        tracker.resolve("h");
        assert!(released_now().is_empty());

        // A new dependency registration is retired by its own terminal call.
        assert!(tracker.should_issue_getblock_for_peers("h", 300, ["peer-c"]));
        tracker.note_dependency_registration("h", 2);
        tracker.resolve("h");
        assert_eq!(released_now(), vec![("h".to_string(), 2)]);

        // Expiry is synchronous too, and nothing is left for the tick drain.
        assert!(tracker.should_issue_getblock_for_peers("e", 400, peers()));
        tracker.note_dependency_registration("e", 3);
        assert!(tracker.drain_timeouts(410).expired.is_empty());
        assert_eq!(tracker.drain_timeouts(440).expired, vec!["e".to_string()]);
        assert_eq!(released_now(), vec![("e".to_string(), 3)]);
        assert!(tracker.take_ended_registrations().is_empty());
    }

    #[test]
    fn ended_registrations_are_bounded() {
        let peers = || ["peer-a".to_string()];
        let total = super::MAX_ENDED_DEPENDENCY_REGISTRATIONS + 10;
        let mut tracker = BlockRequestTracker::with_limits(10, 2, total, total);
        for i in 0..total {
            let hash = format!("dep-{i}");
            assert!(tracker.should_issue_getblock_for_peers(&hash, 100, peers()));
            tracker.note_dependency_registration(&hash, i as u64);
            tracker.resolve(&hash);
        }
        assert_eq!(tracker.ended_registrations_dropped(), 10);
        assert_eq!(
            tracker.take_ended_registrations().len(),
            super::MAX_ENDED_DEPENDENCY_REGISTRATIONS
        );
    }

    #[test]
    fn selected_promotion_retargets_existing_generic_pending() {
        let mut tracker = BlockRequestTracker::with_limits(10, 2, 8, 4);
        assert!(tracker.should_issue_getblock_for_peers(
            "selected-hash",
            100,
            std::iter::empty::<String>(),
        ));
        assert_eq!(
            tracker
                .pending
                .get("selected-hash")
                .and_then(|request| request.peer.as_deref()),
            None
        );

        assert!(tracker.promote_getblock_to_peer("selected-hash", 101, "peer-selected"));
        assert_eq!(
            tracker
                .pending
                .get("selected-hash")
                .and_then(|request| request.peer.as_deref()),
            Some("peer-selected")
        );
        assert_eq!(tracker.pending.len(), 1);
        assert_eq!(
            tracker
                .missing_parent_request_state("selected-hash")
                .requested_from_peers,
            vec!["peer-selected".to_string()]
        );
    }

    #[test]
    fn dedupes_request_within_timeout() {
        let mut tracker = BlockRequestTracker::new(10, 2);
        assert!(tracker.should_issue_getblock("h1", 100));
        assert!(!tracker.should_issue_getblock("h1", 101));
    }

    #[test]
    fn strict_peer_request_respects_per_peer_capacity_without_unassigned_fallback() {
        let mut tracker = BlockRequestTracker::with_limits(10, 2, 4, 1);
        assert!(tracker.should_issue_getblock_from_peer("h1", 100, "peer-a"));
        assert!(!tracker.should_issue_getblock_from_peer("h2", 100, "peer-a"));
        assert_eq!(tracker.pending.len(), 1);
        assert_eq!(
            tracker
                .pending
                .get("h1")
                .and_then(|request| request.peer.as_deref()),
            Some("peer-a")
        );
        assert!(!tracker.pending.contains_key("h2"));
    }

    #[test]
    fn retries_after_timeout_until_limit() {
        let mut tracker = BlockRequestTracker::new(5, 2);
        assert!(tracker.should_issue_getblock("h1", 10));
        assert!(tracker.should_issue_getblock("h1", 20));
        assert!(tracker.should_issue_getblock("h1", 30));
        assert!(!tracker.should_issue_getblock("h1", 40));
    }

    #[test]
    fn drains_timeouts_with_retry_then_expiry() {
        let mut tracker = BlockRequestTracker::new(5, 1);
        assert!(tracker.should_issue_getblock("h1", 10));

        let first = tracker.drain_timeouts(16);
        assert_eq!(first.retryable, vec!["h1"]);
        assert!(first.expired.is_empty());
        assert_eq!(tracker.pending_hashes(), vec!["h1"]);

        let second = tracker.drain_timeouts(27);
        assert!(second.retryable.is_empty());
        assert_eq!(second.expired, vec!["h1"]);
        assert!(tracker.pending_hashes().is_empty());
    }

    #[test]
    fn defers_child_while_parent_request_is_in_flight() {
        let mut tracker = BlockRequestTracker::new(10, 2);
        let known = HashSet::new();
        let schedule = tracker.schedule_header_fetches(
            &[header("parent", &[], 1), header("child", &["parent"], 2)],
            &known,
            100,
        );

        assert_eq!(schedule.ready, vec!["parent"]);
        assert_eq!(schedule.deferred, vec!["child"]);
        assert_eq!(tracker.pending_hashes(), vec!["parent"]);
    }

    #[test]
    fn requests_unknown_missing_parent_before_child() {
        let mut tracker = BlockRequestTracker::new(10, 2);
        let known = HashSet::new();
        let schedule =
            tracker.schedule_header_fetches(&[header("child", &["parent"], 2)], &known, 100);

        assert_eq!(schedule.ready, vec!["parent"]);
        assert_eq!(schedule.deferred, vec!["child"]);
        assert_eq!(tracker.pending_hashes(), vec!["parent"]);
    }

    #[test]
    fn re_tracks_deferred_child_until_all_missing_parents_resolve() {
        let mut tracker = BlockRequestTracker::new(10, 2);
        let known = HashSet::new();
        let schedule = tracker.schedule_header_fetches(
            &[header("child", &["parent-a", "parent-b"], 2)],
            &known,
            100,
        );
        assert_eq!(schedule.ready, vec!["parent-a", "parent-b"]);
        assert_eq!(schedule.deferred, vec!["child"]);

        tracker.resolve("parent-a");
        let known = HashSet::from(["parent-a".to_string()]);
        let still_deferred = tracker.unblock_after_resolve("parent-a", &known, 110);
        assert!(still_deferred.ready.is_empty());
        assert_eq!(still_deferred.deferred, vec!["child"]);

        tracker.resolve("parent-b");
        let known = HashSet::from(["parent-a".to_string(), "parent-b".to_string()]);
        let unblocked = tracker.unblock_after_resolve("parent-b", &known, 120);
        assert_eq!(unblocked.ready, vec!["child"]);
        assert!(unblocked.deferred.is_empty());
    }

    #[test]
    fn caps_pending_requests_and_reports_backpressure() {
        let mut tracker = BlockRequestTracker::with_max_pending(10, 2, 2);

        assert!(tracker.should_issue_getblock("h1", 100));
        assert!(tracker.should_issue_getblock("h2", 100));
        assert!(!tracker.should_issue_getblock("h3", 100));

        assert_eq!(tracker.pending_hashes(), vec!["h1", "h2"]);
        assert_eq!(tracker.take_backpressure_suppressed(), 1);
        assert_eq!(tracker.take_backpressure_suppressed(), 0);
    }

    #[test]
    fn peer_saturation_falls_back_to_unassigned_request() {
        let mut tracker = BlockRequestTracker::with_limits(10, 2, 10, 1);
        assert!(tracker.should_issue_getblock_for_peers("h1", 100, ["peer-a"]));
        assert!(tracker.should_issue_getblock_for_peers("h2", 100, ["peer-b"]));
        assert!(tracker.should_issue_getblock_for_peers("h3", 100, ["peer-a", "peer-b"]));

        let by_peer = tracker.inflight_by_peer();
        assert_eq!(by_peer.get("peer-a"), Some(&1));
        assert_eq!(by_peer.get("peer-b"), Some(&1));
        assert_eq!(
            tracker
                .pending
                .get("h3")
                .and_then(|req| req.peer.as_deref()),
            None
        );
        assert_eq!(tracker.take_fetch_counters().suppressed, 1);
    }

    #[test]
    fn missing_parent_request_retries_next_peer_after_not_found() {
        let mut tracker = BlockRequestTracker::with_limits(5, 1, 10, 10);
        assert!(tracker.should_issue_getblock_for_peers("parent", 100, ["peer-a", "peer-b"]));
        assert_eq!(
            tracker
                .pending
                .get("parent")
                .and_then(|req| req.peer.as_deref()),
            Some("peer-a")
        );

        let outcome = tracker.note_not_found("parent", 101, ["peer-a", "peer-b"]);
        assert!(outcome.retry);
        assert_eq!(outcome.peer.as_deref(), Some("peer-b"));
        assert!(!outcome.all_peers_exhausted);
        assert_eq!(tracker.not_found_peers("parent"), vec!["peer-a"]);
        assert_eq!(
            tracker
                .pending
                .get("parent")
                .and_then(|req| req.peer.as_deref()),
            Some("peer-b")
        );
    }

    #[test]
    fn missing_parent_request_marks_peer_not_found_and_does_not_hammer_same_peer() {
        let mut tracker = BlockRequestTracker::with_limits(5, 1, 10, 10);
        assert!(tracker.should_issue_getblock_for_peers("parent", 100, ["peer-a"]));

        let outcome = tracker.note_not_found("parent", 101, ["peer-a"]);
        assert!(!outcome.retry);
        assert!(outcome.all_peers_exhausted);
        assert_eq!(tracker.not_found_peers("parent"), vec!["peer-a"]);
        assert!(!tracker.pending.contains_key("parent"));
        assert!(tracker.is_all_peers_exhausted("parent"));
        assert!(!tracker.should_issue_getblock_for_peers("parent", 102, ["peer-a"]));
    }

    #[test]
    fn reset_backoff_allows_bounded_recovery_reissue() {
        let mut tracker = BlockRequestTracker::with_limit(5, 1, 2);
        assert!(tracker.should_issue_getblock("parent", 100));
        let outcome = tracker.note_not_found("parent", 101, std::iter::empty::<String>());
        assert!(!outcome.retry);
        assert!(!tracker.should_issue_getblock("parent", 102));

        assert!(tracker.reset_backoff("parent"));
        assert!(tracker.should_issue_getblock("parent", 103));
        assert!(!tracker.reset_backoff("parent"));
    }

    #[test]
    fn successful_blockdata_response_resolves_orphan_request_state() {
        let mut tracker = BlockRequestTracker::with_limits(5, 1, 10, 10);
        assert!(tracker.should_issue_getblock_for_peers("parent", 100, ["peer-a", "peer-b"]));
        let outcome = tracker.note_not_found("parent", 101, ["peer-a", "peer-b"]);
        assert!(outcome.retry);
        assert_eq!(tracker.not_found_peers("parent"), vec!["peer-a"]);

        tracker.resolve("parent");

        assert!(tracker.pending_hashes().is_empty());
        assert!(tracker.not_found_peers("parent").is_empty());
        assert!(!tracker.is_all_peers_exhausted("parent"));
        assert!(tracker.should_issue_getblock_for_peers("parent", 102, ["peer-a"]));
    }

    #[test]
    fn already_pending_request_times_out_and_retries_another_peer() {
        let mut tracker = BlockRequestTracker::with_limits(5, 2, 10, 10);
        assert!(tracker.should_issue_getblock_for_peers("parent", 100, ["peer-a", "peer-b"]));
        assert_eq!(
            tracker.classify_getblock_for_peers("parent", 101, ["peer-a", "peer-b"]),
            GetBlockRequestReadiness::AlreadyPending
        );

        let timed_out = tracker.drain_timeouts(105);
        assert_eq!(timed_out.retryable, vec!["parent"]);
        let outcome = tracker.retry_after_timeout("parent", 105, ["peer-a", "peer-b"]);

        assert!(outcome.retry);
        assert_eq!(outcome.peer.as_deref(), Some("peer-b"));
        assert_eq!(tracker.pending_hashes(), vec!["parent"]);
        assert!(tracker.has_timed_out_peer("parent"));
    }

    #[test]
    fn peer_not_found_rotates_peers_then_marks_exhausted() {
        let mut tracker = BlockRequestTracker::with_limits(5, 2, 10, 10);
        assert!(tracker.should_issue_getblock_for_peers("parent", 100, ["peer-a", "peer-b"]));

        let first = tracker.note_not_found("parent", 101, ["peer-a", "peer-b"]);
        assert!(first.retry);
        assert_eq!(first.peer.as_deref(), Some("peer-b"));
        assert!(!first.all_peers_exhausted);

        let second = tracker.note_not_found("parent", 102, ["peer-a", "peer-b"]);
        assert!(!second.retry);
        assert!(second.all_peers_exhausted);
        assert_eq!(
            tracker.not_found_peers("parent"),
            vec!["peer-a".to_string(), "peer-b".to_string()]
        );
        assert!(tracker.is_all_peers_exhausted("parent"));
    }

    #[test]
    fn inflight_requests_drain_after_timeout_when_peers_exhausted() {
        let mut tracker = BlockRequestTracker::with_limits(5, 1, 10, 10);
        assert!(tracker.should_issue_getblock_for_peers("parent", 100, ["peer-a"]));
        let timed_out = tracker.drain_timeouts(105);
        assert_eq!(timed_out.retryable, vec!["parent"]);

        let outcome = tracker.retry_after_timeout("parent", 105, ["peer-a"]);
        assert!(!outcome.retry);
        assert!(outcome.all_peers_exhausted);
        assert!(tracker.pending_hashes().is_empty());
    }

    #[test]
    fn schedules_parents_before_children_from_headers() {
        let mut scheduler = DependencyAwareFetchScheduler::default();
        scheduler.queue_headers([HeaderFetchCandidate {
            hash: "child".into(),
            parents: vec!["parent".into()],
            height: 2,
        }]);
        let known = HashSet::new();
        let pending = HashSet::new();
        let plan = scheduler.next_requests(&known, &pending, 4);
        assert_eq!(plan.requests, vec!["parent"]);
        assert_eq!(plan.deferred, vec!["child"]);
        assert_eq!(plan.parent_first_requests, 1);
    }

    #[test]
    fn pending_limit_prevents_unbounded_inflight_growth() {
        let mut tracker = BlockRequestTracker::with_limit(10, 2, 2);

        assert!(tracker.should_issue_getblock("h1", 100));
        assert!(tracker.should_issue_getblock("h2", 100));
        assert!(!tracker.should_issue_getblock("h3", 100));
        assert_eq!(tracker.pending_capacity_remaining(), 0);
    }

    #[test]
    fn scheduler_queue_limit_bounds_inventory_backlog() {
        let mut scheduler = DependencyAwareFetchScheduler::with_limit(2);
        let added = scheduler.queue_inventory(["a", "b", "c"]);

        assert_eq!(added, 2);
        assert_eq!(scheduler.queue_depth(), 2);
    }

    #[test]
    fn requests_child_after_parent_is_known() {
        let mut scheduler = DependencyAwareFetchScheduler::default();
        scheduler.queue_headers([HeaderFetchCandidate {
            hash: "child".into(),
            parents: vec!["parent".into()],
            height: 2,
        }]);
        let known = HashSet::from(["parent".to_string()]);
        let pending = HashSet::new();
        let plan = scheduler.next_requests(&known, &pending, 4);
        assert_eq!(plan.requests, vec!["child"]);
        assert!(plan.deferred.is_empty());
    }

    #[test]
    fn rate_limited_root_is_classified_not_hidden() {
        let mut tracker = BlockRequestTracker::with_limit(10, 2, 1);
        assert!(tracker.should_issue_getblock("root-a", 100));

        assert_eq!(
            tracker.classify_getblock_for_peers("root-a", 101, ["peer-a"]),
            super::GetBlockRequestReadiness::AlreadyPending
        );
        assert_eq!(
            tracker.classify_getblock_for_peers("root-b", 101, ["peer-a"]),
            super::GetBlockRequestReadiness::RateLimited
        );
    }

    #[test]
    fn missing_parent_requested_from_peer_with_inventory_hint() {
        let mut tracker = BlockRequestTracker::with_limits(5, 2, 10, 10);
        tracker.note_peer_inventory("peer-b", ["parent"]);
        tracker.note_peer_tip_ancestry("peer-c", Some("tip-c".to_string()), 7, ["other"]);
        tracker.note_peer_sync_state("peer-b", 8, Some("tip-b".to_string()), 11);

        assert!(tracker.should_issue_getblock_for_peers(
            "parent",
            100,
            ["peer-a", "peer-b", "peer-c"]
        ));

        let state = tracker.missing_parent_request_state("parent");
        assert_eq!(state.requested_from_peers, vec!["peer-b"]);
        assert_eq!(state.last_request_unix, Some(100));
        assert_eq!(state.retry_count, 1);
        assert_eq!(
            tracker
                .pending
                .get("parent")
                .and_then(|req| req.peer.as_deref()),
            Some("peer-b")
        );
        let peer_b = tracker
            .peer_sync_hints()
            .into_iter()
            .find(|peer| peer.peer == "peer-b")
            .expect("peer-b snapshot");
        assert_eq!(peer_b.best_height, Some(8));
        assert_eq!(peer_b.selected_tip.as_deref(), Some("tip-b"));
        assert_eq!(peer_b.blue_score, Some(11));
        assert_eq!(peer_b.known_inventory, 1);
        assert!(peer_b.missing_parent_usefulness >= 0);
    }

    #[test]
    fn missing_parent_request_state_tracks_rotation_until_terminal() {
        let mut tracker = BlockRequestTracker::with_limits(5, 2, 10, 10);
        tracker.note_peer_inventory("peer-a", ["parent"]);
        tracker.note_peer_tip_ancestry("peer-b", Some("tip-b".to_string()), 9, ["parent"]);

        assert!(tracker.should_issue_getblock_for_peers("parent", 100, ["peer-a", "peer-b"]));
        let first = tracker.note_not_found("parent", 101, ["peer-a", "peer-b"]);
        assert!(first.retry);
        assert_eq!(first.peer.as_deref(), Some("peer-b"));
        let state = tracker.missing_parent_request_state("parent");
        assert_eq!(state.requested_from_peers, vec!["peer-a", "peer-b"]);
        assert_eq!(state.not_found_from_peers, vec!["peer-a"]);
        assert!(!state.terminal_unavailable_after_all_peers);

        let second = tracker.note_not_found("parent", 102, ["peer-a", "peer-b"]);
        assert!(!second.retry);
        assert!(second.all_peers_exhausted);
        let terminal = tracker.missing_parent_request_state("parent");
        assert_eq!(terminal.not_found_from_peers, vec!["peer-a", "peer-b"]);
        assert!(terminal.terminal_unavailable_after_all_peers);
        assert_eq!(terminal.retry_count, 2);
    }

    #[test]
    fn repeated_missing_parent_reconciliation_is_idempotent_after_exhaustion() {
        let mut tracker = BlockRequestTracker::with_limits(5, 2, 10, 10);
        assert!(tracker.should_issue_getblock_for_peers("parent", 100, ["peer-a"]));
        assert!(
            tracker
                .note_not_found("parent", 101, ["peer-a"])
                .all_peers_exhausted
        );
        let before = tracker.missing_parent_request_state("parent");

        assert!(!tracker.should_issue_getblock_for_peers("parent", 200, ["peer-a"]));
        assert!(!tracker.should_issue_getblock_for_peers("parent", 300, ["peer-a"]));

        assert_eq!(tracker.missing_parent_request_state("parent"), before);
    }

    #[test]
    fn exhausted_missing_parent_suppresses_future_retries() {
        let mut tracker = BlockRequestTracker::with_limits(5, 1, 10, 10);
        assert!(tracker.should_issue_getblock_for_peers("parent", 100, ["peer-a"]));
        let first = tracker.note_not_found("parent", 101, ["peer-a"]);
        assert!(first.all_peers_exhausted);
        assert!(!tracker.should_issue_getblock_for_peers("parent", 200, ["peer-a"]));
        assert!(tracker.is_all_peers_exhausted("parent"));
    }

    #[test]
    fn terminal_parent_reopens_when_peer_inventory_later_advertises_it() {
        let mut tracker = BlockRequestTracker::with_limits(5, 1, 10, 10);
        assert!(tracker.should_issue_getblock_for_peers("parent", 100, ["peer-a"]));
        assert!(
            tracker
                .note_not_found("parent", 101, ["peer-a"])
                .all_peers_exhausted
        );

        tracker.note_peer_inventory("peer-a", ["parent"]);

        assert!(!tracker.is_all_peers_exhausted("parent"));
        let state = tracker.missing_parent_request_state("parent");
        assert_eq!(state.reopened_total, 1);
        assert_eq!(
            state.reopen_reason.as_deref(),
            Some("peer_inventory_advertised_hash")
        );
        assert!(tracker.should_issue_getblock_for_peers("parent", 200, ["peer-a"]));
    }

    #[test]
    fn selected_header_availability_reopens_terminal_hash_for_directed_fetch() {
        let mut tracker = BlockRequestTracker::with_limits(5, 1, 10, 10);
        assert!(tracker.should_issue_getblock_for_peers("parent", 100, ["peer-a"]));
        assert!(
            tracker
                .note_not_found("parent", 101, ["peer-a"])
                .all_peers_exhausted
        );
        assert!(!tracker.promote_getblock_to_peer("parent", 102, "peer-a"));

        tracker.note_selected_header_availability("peer-a", ["parent"]);

        let state = tracker.missing_parent_request_state("parent");
        assert!(!state.terminal_unavailable_after_all_peers);
        assert_eq!(state.reopened_total, 1);
        assert_eq!(
            state.reopen_reason.as_deref(),
            Some("selected_header_peer_availability")
        );
        assert!(tracker.promote_getblock_to_peer("parent", 103, "peer-a"));
        assert_eq!(
            tracker
                .pending
                .get("parent")
                .and_then(|request| request.peer.as_deref()),
            Some("peer-a")
        );
    }

    #[test]
    fn selected_parent_reference_reopens_terminal_parent_for_same_peer() {
        let mut tracker = BlockRequestTracker::with_limits(5, 1, 10, 10);
        assert!(tracker.should_issue_getblock_from_peer("parent", 100, "peer-a"));
        assert!(
            tracker
                .note_not_found("parent", 101, ["peer-a"])
                .all_peers_exhausted
        );
        assert!(!tracker.promote_getblock_to_peer("parent", 102, "peer-a"));

        tracker.note_selected_parent_references("peer-a", ["parent"]);

        let state = tracker.missing_parent_request_state("parent");
        assert!(!state.terminal_unavailable_after_all_peers);
        assert_eq!(state.reopened_total, 1);
        assert_eq!(
            state.reopen_reason.as_deref(),
            Some("selected_block_parent_reference")
        );
        assert!(tracker.promote_getblock_to_peer("parent", 103, "peer-a"));
        assert_eq!(
            tracker
                .pending
                .get("parent")
                .and_then(|request| request.peer.as_deref()),
            Some("peer-a")
        );
    }

    #[test]
    fn unchanged_peer_inventory_generation_does_not_retry_terminal_parent() {
        let mut tracker = BlockRequestTracker::with_limits(5, 1, 10, 10);
        assert!(tracker.should_issue_getblock_for_peers("parent", 100, ["peer-a"]));
        assert!(
            tracker
                .note_not_found("parent", 101, ["peer-a"])
                .all_peers_exhausted
        );

        assert!(!tracker.should_issue_getblock_for_peers("parent", 200, ["peer-a"]));
        assert!(!tracker.should_issue_getblock_for_peers("parent", 300, ["peer-a"]));
        tracker.note_peer_inventory("peer-a", ["other-parent"]);
        assert!(!tracker.should_issue_getblock_for_peers("parent", 400, ["peer-a"]));
        let state = tracker.missing_parent_request_state("parent");
        assert!(state.terminal_unavailable_after_all_peers);
        assert_eq!(state.reopened_total, 0);
    }

    #[test]
    fn quiescence_rearms_recoverable_terminal_parent_once_per_window() {
        let mut tracker = BlockRequestTracker::with_limits(5, 1, 10, 10);
        assert!(tracker.should_issue_getblock_for_peers("parent", 100, ["peer-a"]));
        assert!(
            tracker
                .note_not_found("parent", 101, ["peer-a"])
                .all_peers_exhausted
        );

        assert_eq!(tracker.note_quiescence_recovery_window(["parent"]), 1);
        let state = tracker.missing_parent_request_state("parent");
        assert!(!state.terminal_unavailable_after_all_peers);
        assert_eq!(
            state.reopen_reason.as_deref(),
            Some("quiescence_recovery_window")
        );
    }

    #[test]
    fn peer_set_change_reopens_terminal_parent_with_generation_digest() {
        let mut tracker = BlockRequestTracker::with_limits(5, 1, 10, 10);
        assert!(tracker.should_issue_getblock_for_peers("parent", 100, ["peer-a"]));
        assert!(
            tracker
                .note_not_found("parent", 101, ["peer-a"])
                .all_peers_exhausted
        );
        let terminal = tracker.missing_parent_request_state("parent");
        assert_eq!(terminal.terminal_generation, 0);
        assert_eq!(terminal.terminal_at_unix, Some(101));

        assert_eq!(tracker.note_peer_set_changed(), 1);
        let reopened = tracker.missing_parent_request_state("parent");
        assert!(!reopened.terminal_unavailable_after_all_peers);
        assert_eq!(reopened.reopened_total, 1);
        assert_eq!(reopened.reopen_reason.as_deref(), Some("peer_set_changed"));
    }
}

#[cfg(test)]
mod pending_not_found_correlation_tests {
    use super::*;

    #[test]
    fn not_found_is_accepted_only_for_the_pending_peer() {
        let mut tracker = BlockRequestTracker::with_limits(2, 2, 8, 4);
        assert!(!tracker.should_accept_not_found_from_peer("missing", Some("peer-a")));

        assert!(tracker.should_issue_getblock_from_peer("missing", 10, "peer-a"));
        assert!(tracker.should_accept_not_found_from_peer("missing", Some("peer-a")));
        assert!(!tracker.should_accept_not_found_from_peer("missing", Some("peer-b")));
        assert!(!tracker.should_accept_not_found_from_peer("missing", None));

        tracker.resolve("missing");
        assert!(!tracker.should_accept_not_found_from_peer("missing", Some("peer-a")));
    }

    #[test]
    fn unassigned_broadcast_request_accepts_first_real_peer_response() {
        let mut tracker = BlockRequestTracker::with_limits(2, 2, 8, 4);
        assert!(tracker.should_issue_getblock_for_peers(
            "broadcast-missing",
            10,
            std::iter::empty::<String>(),
        ));
        assert!(tracker.should_accept_not_found_from_peer("broadcast-missing", Some("peer-a")));
    }
}

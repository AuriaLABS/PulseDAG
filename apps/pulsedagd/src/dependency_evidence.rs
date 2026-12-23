//! Evidence that a missing parent is worth a registered (budget-exempt)
//! generic GetBlock request (#1684, option A of the issue's design note).
//!
//! Orphans enter the pool before their PoW can be checked against consensus
//! (that needs the parents), and PoW at a claimed difficulty alone is nearly
//! free near the PoW limit. A parent therefore only counts as a dependency
//! when at least one orphan child that actually lists it as a parent carries:
//!
//! 1. a canonically encoded difficulty no easier than the *local* expected
//!    difficulty relaxed by `DEPENDENCY_EVIDENCE_MAX_EASIER_TARGET_SHIFT`
//!    bits (target at most 2^shift times the local expected target), and
//! 2. valid PoW at that difficulty for the protocol in force: the activated
//!    identity's chain-bound PoW and header version, or legacy v1 PoW with
//!    a v1 header.
//!
//! What this does and does not establish:
//! - The floor is relative to the local node's expected difficulty, not to
//!   current network work. A fabricated child costs at least 1/16 of the
//!   *local* expected work per block. While the local chain is near the PoW
//!   limit (new or idle networks), that cost is negligible.
//! - If the network's difficulty rose while the local tip is stale, the
//!   local floor is easier than current network work, so it is *more*
//!   permissive relative to the network, not stricter.
//! - If the network's difficulty fell by more than 16x relative to the
//!   local expectation, honest children miss the floor and their parents
//!   fall back to the ordinary budget.
//! - It is not proof of ancestry anchored in the local selected chain;
//!   selected-chain recovery uses correlated peer-addressed requests.
//!
//! Work is bounded: results are cached per immutable header, protocol
//! domain and local expected bits ([`DependencyEvidenceCache`], at most
//! `MAX_DEPENDENCY_EVIDENCE_CACHE_ENTRIES`), and one query evaluates at most
//! `MAX_UNCACHED_EVALUATIONS_PER_QUERY` uncached children. When that budget
//! runs out without a positive result, the parent is treated as not backed
//! and its answer stays inside the ordinary budget.

use std::collections::{HashMap, VecDeque};

use pulsedag_core::pow::{bits_from_target, target_from_bits, PowTarget};
use pulsedag_core::protocol::BLOCK_HEADER_VERSION_V1;
use pulsedag_core::state::ChainState;
use pulsedag_core::types::{compute_block_hash, BlockHeader};
use pulsedag_core::{
    expected_difficulty, validate_pow_for_protocol, validate_pow_header, ProtocolActivationIdentity,
};

/// A child's target may be at most `2^4 = 16` times the local expected
/// target. Provisional: tune with multi-node evidence. See the module docs
/// for what the floor does and does not bound.
pub const DEPENDENCY_EVIDENCE_MAX_EASIER_TARGET_SHIFT: u32 = 4;

/// Uncached dependency-evidence evaluations orphan recovery may spend per
/// tick, shared across all roots it inspects.
pub const ORPHAN_RECOVERY_MAX_EVALUATIONS_PER_TICK: usize = 64;

/// Orphan recovery roots inspected per tick (each costs a header hash and a
/// cache lookup per listed orphan even when cached).
pub const ORPHAN_RECOVERY_MAX_ROOTS_SCANNED_PER_TICK: usize = 256;

/// Orphan children visited per tick across all roots, cached or not
/// (each costs a header hash and a cache lookup).
pub const ORPHAN_RECOVERY_MAX_CHILD_LOOKUPS_PER_TICK: usize = 1024;

/// Orphan children visited for one root in one visit, before moving on.
pub const ORPHAN_RECOVERY_MAX_CHILD_LOOKUPS_PER_ROOT: usize = 64;

/// Where the next orphan recovery scan resumes: the last root fully
/// handled, and for roots left unfinished the last child inspected, so
/// progress through a root's children does not depend on the evidence
/// cache (which can evict) and survives across ticks.
#[derive(Debug, Default, Clone)]
pub struct OrphanRootCursor {
    last: Option<String>,
    child_progress: HashMap<String, String>,
    expected_bits: Option<u32>,
}

/// Result of one bounded orphan recovery scan.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct OrphanRootSelection {
    /// Evidence-backed parents, in scan order.
    pub selected: Vec<String>,
    /// Roots inspected and found without evidence.
    pub skipped_without_evidence: u64,
    /// Roots whose own answer needed more than one root's share.
    pub deferred: u64,
    /// Roots inspected in this call.
    pub scanned: usize,
    /// Orphan children visited in this call (cached or evaluated).
    pub child_lookups: usize,
    /// A shared per-tick budget ran out before the scan finished.
    pub budget_exhausted: bool,
}

/// Outcome of one bounded pass over a parent's orphan children.
enum ChildScan {
    Evidence,
    NoEvidence,
    /// Budget ran out; resume after this child (if any was finished).
    Paused(Option<String>),
}

/// Uncached evaluations readiness classification may spend per second.
///
/// Above the p2p layer's per-node unique-block admission rate (64 per
/// second), so classification keeps up with what can arrive and unknowns do
/// not accumulate, while the work stays bounded.
pub const MAX_READINESS_EVALUATIONS_PER_SECOND: usize = 256;

/// Readiness classification of pending missing-parent blocks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PendingEvidenceCounts {
    /// All pending blocks seen.
    pub raw: usize,
    /// Pending blocks with dependency PoW evidence.
    pub verified: usize,
    /// Pending blocks evaluated as not evidence.
    pub invalid: usize,
    /// Pending blocks not yet evaluated (budget exhausted, uncached).
    pub deferred: usize,
    /// Pending entries that wait for nothing: already in the DAG (for
    /// example imported by fast sync) or with every parent present.
    pub resolved: usize,
}

impl PendingEvidenceCounts {
    /// Pending blocks that may still be recovery: verified or unknown.
    pub fn possible_recovery(&self) -> usize {
        self.verified.saturating_add(self.deferred)
    }
}

/// Cached evidence results (FIFO eviction).
pub const MAX_DEPENDENCY_EVIDENCE_CACHE_ENTRIES: usize = 4096;

/// Uncached PoW evaluations allowed per query.
pub const MAX_UNCACHED_EVALUATIONS_PER_QUERY: usize = 8;

/// `target << shift`, saturating at the all-ones target.
fn target_shl_saturating(target: &PowTarget, shift: u32) -> PowTarget {
    let mut value = *target;
    for _ in 0..shift {
        if value[0] & 0x80 != 0 {
            return [0xff; 32];
        }
        let mut carry = 0u8;
        for byte in value.iter_mut().rev() {
            let next_carry = *byte >> 7;
            *byte = (*byte << 1) | carry;
            carry = next_carry;
        }
    }
    value
}

/// Compact difficulty in its canonical encoding (the one `bits_from_target`
/// produces), so one target cannot be presented under several encodings.
fn difficulty_is_canonical(bits: u32) -> bool {
    bits_from_target(&target_from_bits(bits)) == bits
}

/// Whether `bits` is no easier than `expected_bits` relaxed by
/// `DEPENDENCY_EVIDENCE_MAX_EASIER_TARGET_SHIFT`. Targets are big-endian, so
/// byte-wise comparison is numeric comparison.
fn difficulty_meets_floor(expected_bits: u32, bits: u32) -> bool {
    let floor = target_shl_saturating(
        &target_from_bits(expected_bits),
        DEPENDENCY_EVIDENCE_MAX_EASIER_TARGET_SHIFT,
    );
    target_from_bits(bits) <= floor
}

/// Uncached evaluation: encoding and floor first (cheap), then the header
/// version and PoW for the protocol in force.
fn evaluate_header(
    state: &ChainState,
    identity: Option<&ProtocolActivationIdentity>,
    expected_bits: u32,
    header: &BlockHeader,
) -> bool {
    if !difficulty_is_canonical(header.difficulty)
        || !difficulty_meets_floor(expected_bits, header.difficulty)
    {
        return false;
    }
    match identity {
        // Also checks the identity's header version and chain binding.
        Some(identity) => validate_pow_for_protocol(header, state, identity).is_ok(),
        None => header.version == BLOCK_HEADER_VERSION_V1 && validate_pow_header(header).is_ok(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct EvidenceKey {
    /// Digest of the full canonical header, so the key covers every field.
    header_digest: String,
    /// Protocol domain: activated identity fingerprint, or legacy.
    domain: String,
    expected_bits: u32,
}

/// Bounded cache of evidence results plus counters for tests and telemetry.
#[derive(Debug, Default)]
pub struct DependencyEvidenceCache {
    results: HashMap<EvidenceKey, bool>,
    order: VecDeque<EvidenceKey>,
    /// Second of the current readiness evaluation window.
    readiness_window_unix: u64,
    /// Readiness evaluations left in that window.
    readiness_budget: usize,
    pub evaluations: u64,
    pub cache_hits: u64,
    pub budget_exhausted: u64,
}

fn protocol_domain(
    state: &ChainState,
    identity: Option<&ProtocolActivationIdentity>,
) -> Option<String> {
    // Reject reserved chains and mismatched identities before a cached positive
    // can trigger requests for missing parents without another proof check.
    match identity {
        None => {
            pulsedag_core::pow_protocol::resolve_legacy_pow_fallback(state).ok()?;
            Some("legacy-v1".to_string())
        }
        Some(identity) => {
            pulsedag_core::resolve_pow_validation_path(identity, state).ok()?;
            identity.fingerprint().ok()
        }
    }
}

impl DependencyEvidenceCache {
    fn insert(&mut self, key: EvidenceKey, value: bool) {
        if self.results.insert(key.clone(), value).is_none() {
            self.order.push_back(key);
            while self.order.len() > MAX_DEPENDENCY_EVIDENCE_CACHE_ENTRIES {
                if let Some(oldest) = self.order.pop_front() {
                    self.results.remove(&oldest);
                }
            }
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.results.len()
    }

    /// Cached result for `header`, or evaluate it if `budget` allows.
    /// `None` means the budget ran out before a result was available.
    fn evidence(
        &mut self,
        state: &ChainState,
        identity: Option<&ProtocolActivationIdentity>,
        domain: &str,
        expected_bits: u32,
        header: &BlockHeader,
        budget: &mut usize,
    ) -> Option<bool> {
        let key = EvidenceKey {
            header_digest: compute_block_hash(header),
            domain: domain.to_string(),
            expected_bits,
        };
        if let Some(result) = self.results.get(&key) {
            self.cache_hits = self.cache_hits.saturating_add(1);
            return Some(*result);
        }
        if *budget == 0 {
            return None;
        }
        *budget -= 1;
        self.evaluations = self.evaluations.saturating_add(1);
        let result = evaluate_header(state, identity, expected_bits, header);
        self.insert(key, result);
        Some(result)
    }

    /// Whether `header` (a received block that needs its parents) is
    /// evidence for registering requests for those parents.
    pub fn header_is_dependency_evidence(
        &mut self,
        state: &ChainState,
        identity: Option<&ProtocolActivationIdentity>,
        header: &BlockHeader,
    ) -> bool {
        let Some(domain) = protocol_domain(state, identity) else {
            return false;
        };
        let mut budget = MAX_UNCACHED_EVALUATIONS_PER_QUERY;
        self.evidence(
            state,
            identity,
            &domain,
            expected_difficulty(state),
            header,
            &mut budget,
        )
        .unwrap_or(false)
    }

    /// Classify pending missing-parent blocks for readiness at `now_unix`.
    ///
    /// Each block is `verified` (cached or evaluated as dependency
    /// evidence), `invalid` (evaluated as not evidence) or `deferred` (not
    /// cached and past this second's evaluation budget, so unknown). Unknown
    /// is not invalid: callers must treat `deferred` as possible recovery.
    /// Uncached evaluations share a budget of
    /// [`MAX_READINESS_EVALUATIONS_PER_SECOND`] per second across calls;
    /// cached results cost nothing, so every pending block is classified
    /// within `ceil(deferred / budget)` seconds whatever the iteration order,
    /// as long as the results stay cached.
    pub fn classify_pending<'a>(
        &mut self,
        state: &ChainState,
        identity: Option<&ProtocolActivationIdentity>,
        now_unix: u64,
        blocks: impl IntoIterator<Item = &'a pulsedag_core::types::Block>,
    ) -> PendingEvidenceCounts {
        self.classify_pending_at(
            state,
            identity,
            expected_difficulty(state),
            now_unix,
            blocks,
        )
    }

    fn classify_pending_at<'a>(
        &mut self,
        state: &ChainState,
        identity: Option<&ProtocolActivationIdentity>,
        expected_bits: u32,
        now_unix: u64,
        blocks: impl IntoIterator<Item = &'a pulsedag_core::types::Block>,
    ) -> PendingEvidenceCounts {
        if now_unix != self.readiness_window_unix {
            self.readiness_window_unix = now_unix;
            self.readiness_budget = MAX_READINESS_EVALUATIONS_PER_SECOND;
        }
        let mut counts = PendingEvidenceCounts::default();
        let domain = protocol_domain(state, identity);
        let mut budget = self.readiness_budget;
        for block in blocks {
            counts.raw += 1;
            if state.dag.blocks.contains_key(&block.hash)
                || block
                    .header
                    .parents
                    .iter()
                    .all(|parent| state.dag.blocks.contains_key(parent))
            {
                counts.resolved += 1;
                continue;
            }
            let Some(domain) = domain.as_deref() else {
                // No protocol domain: nothing can be evidence.
                counts.invalid += 1;
                continue;
            };
            match self.evidence(
                state,
                identity,
                domain,
                expected_bits,
                &block.header,
                &mut budget,
            ) {
                Some(true) => counts.verified += 1,
                Some(false) => counts.invalid += 1,
                None => counts.deferred += 1,
            }
        }
        self.readiness_budget = budget;
        counts
    }

    /// Whether some orphan that lists `parent` among its header's parents
    /// carries dependency evidence.
    pub fn parent_has_dependency_evidence(
        &mut self,
        state: &ChainState,
        identity: Option<&ProtocolActivationIdentity>,
        parent: &str,
    ) -> bool {
        self.parent_has_dependency_evidence_at(state, identity, expected_difficulty(state), parent)
    }

    fn parent_has_dependency_evidence_at(
        &mut self,
        state: &ChainState,
        identity: Option<&ProtocolActivationIdentity>,
        expected_bits: u32,
        parent: &str,
    ) -> bool {
        let mut budget = MAX_UNCACHED_EVALUATIONS_PER_QUERY;
        match self.parent_evidence_with_budget(state, identity, expected_bits, parent, &mut budget)
        {
            Some(found) => found,
            None => {
                self.budget_exhausted = self.budget_exhausted.saturating_add(1);
                false
            }
        }
    }

    /// Like [`Self::parent_has_dependency_evidence`], spending at most
    /// `budget` uncached evaluations: `None` when the budget ran out before
    /// an answer (unknown, not "no evidence").
    fn parent_evidence_with_budget(
        &mut self,
        state: &ChainState,
        identity: Option<&ProtocolActivationIdentity>,
        expected_bits: u32,
        parent: &str,
        budget: &mut usize,
    ) -> Option<bool> {
        let domain = protocol_domain(state, identity)?;
        let children = state
            .orphan_parent_index
            .get(parent)
            .into_iter()
            .flatten()
            .filter_map(|child| state.orphan_blocks.get(child))
            // The index is not trusted alone: the header must list the parent.
            .filter(|child| child.header.parents.iter().any(|p| p == parent));
        for child in children {
            if self.evidence(
                state,
                identity,
                &domain,
                expected_bits,
                &child.header,
                budget,
            )? {
                return Some(true);
            }
        }
        Some(false)
    }

    /// Pick up to `limit` evidence-backed parents among the sorted orphan
    /// recovery `roots`, with bounded work per call.
    ///
    /// Per call: at most [`ORPHAN_RECOVERY_MAX_ROOTS_SCANNED_PER_TICK`] roots,
    /// [`ORPHAN_RECOVERY_MAX_CHILD_LOOKUPS_PER_TICK`] orphan children visited
    /// (cached or not) and [`ORPHAN_RECOVERY_MAX_EVALUATIONS_PER_TICK`]
    /// uncached evaluations, shared; per root and visit at most
    /// [`ORPHAN_RECOVERY_MAX_CHILD_LOOKUPS_PER_ROOT`] children and
    /// [`MAX_UNCACHED_EVALUATIONS_PER_QUERY`] evaluations. The scan starts
    /// after `cursor` and wraps. A root left unfinished keeps its position
    /// among its (sorted) children in the cursor, so every visit makes
    /// progress whatever the cache evicts, and a root is resumed first when
    /// the shared budget ran out on it. Positions reset when the expected
    /// difficulty changes, so children are re-judged against the new target.
    pub fn select_evidence_backed_roots(
        &mut self,
        state: &ChainState,
        identity: Option<&ProtocolActivationIdentity>,
        roots: &[String],
        cursor: &mut OrphanRootCursor,
        limit: usize,
    ) -> OrphanRootSelection {
        let expected_bits = expected_difficulty(state);
        self.select_evidence_backed_roots_at(state, identity, expected_bits, roots, cursor, limit)
    }

    fn select_evidence_backed_roots_at(
        &mut self,
        state: &ChainState,
        identity: Option<&ProtocolActivationIdentity>,
        expected_bits: u32,
        roots: &[String],
        cursor: &mut OrphanRootCursor,
        limit: usize,
    ) -> OrphanRootSelection {
        let mut selection = OrphanRootSelection::default();
        if cursor.expected_bits != Some(expected_bits) {
            cursor.child_progress.clear();
            cursor.expected_bits = Some(expected_bits);
        }
        cursor
            .child_progress
            .retain(|root, _| roots.binary_search(root).is_ok());
        if roots.is_empty() || limit == 0 {
            return selection;
        }
        let Some(domain) = protocol_domain(state, identity) else {
            return selection;
        };
        let start = cursor.last.as_deref().map_or(0, |last| {
            roots.partition_point(|root| root.as_str() <= last)
        }) % roots.len();
        let mut tick_evaluations = ORPHAN_RECOVERY_MAX_EVALUATIONS_PER_TICK;
        let mut tick_lookups = ORPHAN_RECOVERY_MAX_CHILD_LOOKUPS_PER_TICK;
        for offset in 0..roots.len().min(ORPHAN_RECOVERY_MAX_ROOTS_SCANNED_PER_TICK) {
            let root = &roots[(start + offset) % roots.len()];
            let mut evaluations = MAX_UNCACHED_EVALUATIONS_PER_QUERY.min(tick_evaluations);
            let mut lookups = ORPHAN_RECOVERY_MAX_CHILD_LOOKUPS_PER_ROOT.min(tick_lookups);
            let (evaluations_share, lookups_share) = (evaluations, lookups);
            let after = cursor.child_progress.get(root).cloned();
            let scan = self.scan_children(
                state,
                identity,
                &domain,
                expected_bits,
                root,
                after.as_deref(),
                &mut evaluations,
                &mut lookups,
            );
            tick_evaluations -= evaluations_share - evaluations;
            tick_lookups -= lookups_share - lookups;
            selection.child_lookups += lookups_share - lookups;
            match scan {
                ChildScan::Evidence => {
                    cursor.child_progress.remove(root);
                    selection.selected.push(root.clone());
                }
                ChildScan::NoEvidence => {
                    cursor.child_progress.remove(root);
                    selection.skipped_without_evidence =
                        selection.skipped_without_evidence.saturating_add(1);
                }
                ChildScan::Paused(last) => {
                    if let Some(last) = last {
                        cursor.child_progress.insert(root.clone(), last);
                    }
                    if tick_evaluations == 0 || tick_lookups == 0 {
                        // Out of work for this call: resume at this root.
                        selection.budget_exhausted = true;
                        break;
                    }
                    // Its own share ran out: come back to it next rotation,
                    // from where it stopped.
                    selection.deferred = selection.deferred.saturating_add(1);
                }
            }
            selection.scanned += 1;
            cursor.last = Some(root.clone());
            if selection.selected.len() >= limit {
                break;
            }
        }
        selection
    }

    /// Visit `parent`'s orphan children after `after`, in order, within the
    /// given budgets.
    #[allow(clippy::too_many_arguments)]
    fn scan_children(
        &mut self,
        state: &ChainState,
        identity: Option<&ProtocolActivationIdentity>,
        domain: &str,
        expected_bits: u32,
        parent: &str,
        after: Option<&str>,
        evaluations: &mut usize,
        lookups: &mut usize,
    ) -> ChildScan {
        use std::ops::Bound::{Excluded, Unbounded};
        let Some(children) = state.orphan_parent_index.get(parent) else {
            return ChildScan::NoEvidence;
        };
        let range = match after {
            Some(after) => children.range::<str, _>((Excluded(after), Unbounded)),
            None => children.range::<str, _>((Unbounded, Unbounded)),
        };
        let mut last: Option<String> = after.map(str::to_string);
        for child_hash in range {
            if *lookups == 0 {
                return ChildScan::Paused(last);
            }
            *lookups -= 1;
            // The index is not trusted alone: the header must list the parent.
            if let Some(child) = state
                .orphan_blocks
                .get(child_hash)
                .filter(|child| child.header.parents.iter().any(|p| p == parent))
            {
                match self.evidence(
                    state,
                    identity,
                    domain,
                    expected_bits,
                    &child.header,
                    evaluations,
                ) {
                    Some(true) => return ChildScan::Evidence,
                    Some(false) => {}
                    None => {
                        // Not counted as visited: retried on the next visit.
                        *lookups += 1;
                        return ChildScan::Paused(last);
                    }
                }
            }
            last = Some(child_hash.clone());
        }
        ChildScan::NoEvidence
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulsedag_core::genesis::init_chain_state;
    use pulsedag_core::mine_header;
    use pulsedag_core::pow::bits_from_target;
    use pulsedag_core::retarget::CONSENSUS_POW_LIMIT_BITS;
    use pulsedag_core::types::{compute_block_hash, Block};

    #[test]
    fn target_shift_doubles_and_saturates() {
        let mut one = [0u8; 32];
        one[31] = 1;
        let mut sixteen = [0u8; 32];
        sixteen[31] = 16;
        assert_eq!(target_shl_saturating(&one, 4), sixteen);
        let mut carry = [0u8; 32];
        carry[31] = 0x80;
        let mut carried = [0u8; 32];
        carried[30] = 1;
        assert_eq!(target_shl_saturating(&carry, 1), carried);
        let mut high = [0u8; 32];
        high[0] = 0x40;
        assert_eq!(target_shl_saturating(&high, 2), [0xff; 32]);
    }

    /// An expected difficulty well below the PoW limit, so the relaxed
    /// floor does not saturate.
    const HARD_EXPECTED_BITS: u32 = 0x1d00_ffff;

    fn shifted_bits(bits: u32, harder: bool, shift: u32) -> u32 {
        let mut target = target_from_bits(bits);
        if harder {
            for _ in 0..shift {
                let mut carry = 0u8;
                for byte in target.iter_mut() {
                    let next = *byte & 1;
                    *byte = (*byte >> 1) | (carry << 7);
                    carry = next;
                }
            }
        } else {
            target = target_shl_saturating(&target, shift);
        }
        bits_from_target(&target)
    }

    #[test]
    fn difficulty_floor_accepts_harder_and_bounded_easier_children() {
        let expected = HARD_EXPECTED_BITS;
        let floor = target_shl_saturating(
            &target_from_bits(expected),
            DEPENDENCY_EVIDENCE_MAX_EASIER_TARGET_SHIFT,
        );
        assert_ne!(floor, [0xff; 32], "fixture must not saturate");
        assert!(difficulty_meets_floor(expected, expected));
        assert!(difficulty_meets_floor(
            expected,
            shifted_bits(expected, true, 8)
        ));
        assert!(difficulty_meets_floor(
            expected,
            shifted_bits(expected, false, DEPENDENCY_EVIDENCE_MAX_EASIER_TARGET_SHIFT)
        ));
        assert!(!difficulty_meets_floor(
            expected,
            shifted_bits(
                expected,
                false,
                DEPENDENCY_EVIDENCE_MAX_EASIER_TARGET_SHIFT + 1
            )
        ));
        // A child at the PoW limit (nearly free PoW) is not evidence.
        assert!(!difficulty_meets_floor(expected, CONSENSUS_POW_LIMIT_BITS));
        // On a chain still at the PoW limit everything passes the floor; the
        // PoW check alone applies there.
        assert!(difficulty_meets_floor(
            CONSENSUS_POW_LIMIT_BITS,
            CONSENSUS_POW_LIMIT_BITS
        ));
    }

    #[test]
    fn cheap_child_at_pow_limit_is_not_evidence_on_a_hard_chain() {
        let base = init_chain_state("testnet".into());
        let parent = "ab".repeat(32);
        let cheap = orphan_child(&base, &parent, CONSENSUS_POW_LIMIT_BITS, true);
        assert!(
            validate_pow_header(&cheap.header).is_ok(),
            "valid PoW at its own bits"
        );
        let state = with_orphan(base, &parent, cheap);
        assert!(
            DependencyEvidenceCache::default().parent_has_dependency_evidence_at(
                &state,
                None,
                CONSENSUS_POW_LIMIT_BITS,
                &parent
            )
        );
        assert!(
            !DependencyEvidenceCache::default().parent_has_dependency_evidence_at(
                &state,
                None,
                HARD_EXPECTED_BITS,
                &parent
            )
        );
    }

    fn orphan_child(state: &ChainState, parent: &str, bits: u32, mined: bool) -> Block {
        let mut header = state
            .dag
            .blocks
            .get(&state.dag.genesis_hash)
            .expect("genesis")
            .header
            .clone();
        header.parents = vec![parent.to_string()];
        header.height = 5;
        header.difficulty = bits;
        header.nonce = 0;
        if mined {
            let (mined, accepted, _, _) = mine_header(header, 10_000_000);
            assert!(accepted, "mine at this difficulty");
            header = mined;
        } else {
            // Find a nonce that does NOT satisfy the target.
            while validate_pow_header(&header).is_ok() {
                header.nonce += 1;
            }
        }
        Block {
            hash: compute_block_hash(&header),
            header,
            transactions: Vec::new(),
        }
    }

    fn with_orphan(mut state: ChainState, parent: &str, child: Block) -> ChainState {
        state
            .orphan_parent_index
            .entry(parent.to_string())
            .or_default()
            .insert(child.hash.clone());
        state.orphan_blocks.insert(child.hash.clone(), child);
        state
    }

    #[test]
    fn pulsehash_reservations_stop_legacy_evidence_even_with_a_warm_cache() {
        let base = init_chain_state("ordinary-v1".into());
        let reserved = init_chain_state(pulsedag_core::pow_v3::K32_SETTLEMENT_CHAIN.into());
        let header = orphan_child(&base, &"42".repeat(32), expected_difficulty(&base), true).header;
        let mut cache = DependencyEvidenceCache::default();
        assert!(cache.header_is_dependency_evidence(&base, None, &header));
        assert!(!cache.header_is_dependency_evidence(&reserved, None, &header));
        assert_eq!((cache.evaluations, cache.cache_hits), (1, 0));
        assert!(cache.header_is_dependency_evidence(&base, None, &header));
        assert_eq!(cache.cache_hits, 1);
        let mut cold = DependencyEvidenceCache::default();
        assert!(!cold.header_is_dependency_evidence(&reserved, None, &header));
        assert_eq!(cold.len(), 0);

        let legacy = ProtocolActivationIdentity::legacy_from_state(&base);
        assert!(cache.header_is_dependency_evidence(&base, Some(&legacy), &header));
        let foreign = init_chain_state("another-v1".into());
        assert!(!cache.header_is_dependency_evidence(&foreign, Some(&legacy), &header));
        let mut different_genesis = base;
        different_genesis.dag.genesis_hash = "33".repeat(32);
        assert!(!cache.header_is_dependency_evidence(&different_genesis, Some(&legacy), &header));
        assert_eq!((cache.evaluations, cache.cache_hits), (2, 1));
    }

    #[test]
    fn activated_v2_evidence_uses_chain_bound_pow_and_header_version() {
        let base = init_chain_state("pulsedag-testnet-v2".into());
        let identity = ProtocolActivationIdentity::activated_v2(
            base.chain_id.clone(),
            base.dag.genesis_hash.clone(),
            pulsedag_core::GHOSTDAG_V1_ORDERING_VERSION,
        );
        let parent = "11".repeat(32);
        let mut header = BlockHeader {
            version: pulsedag_core::BLOCK_HEADER_VERSION_V2,
            parents: vec![parent.clone()],
            timestamp: 1_700_000_000,
            difficulty: CONSENSUS_POW_LIMIT_BITS,
            nonce: 0,
            merkle_root: "33".repeat(32),
            state_root: "44".repeat(32),
            blue_score: 5,
            height: 6,
        };
        while validate_pow_for_protocol(&header, &base, &identity).is_err() {
            header.nonce += 1;
        }
        let v2_child = Block {
            hash: compute_block_hash(&header),
            header,
            transactions: Vec::new(),
        };
        let state = with_orphan(base.clone(), &parent, v2_child);
        assert!(
            DependencyEvidenceCache::default().parent_has_dependency_evidence_at(
                &state,
                Some(&identity),
                CONSENSUS_POW_LIMIT_BITS,
                &parent
            )
        );
        // Same PoW-valid child under another chain id is not evidence.
        let mut other_chain = identity.clone();
        other_chain.chain_id = "pulsedag-private".into();
        assert!(
            !DependencyEvidenceCache::default().parent_has_dependency_evidence_at(
                &state,
                Some(&other_chain),
                CONSENSUS_POW_LIMIT_BITS,
                &parent
            )
        );

        // A legacy v1 child does not satisfy an activated v2 identity.
        let v1_child = orphan_child(&base, &parent, CONSENSUS_POW_LIMIT_BITS, true);
        let state = with_orphan(base, &parent, v1_child);
        assert!(
            !DependencyEvidenceCache::default().parent_has_dependency_evidence_at(
                &state,
                Some(&identity),
                CONSENSUS_POW_LIMIT_BITS,
                &parent
            )
        );
    }

    #[test]
    fn parent_evidence_requires_floor_and_valid_pow_of_a_needing_orphan() {
        let base = init_chain_state("testnet".into());
        let parent = "ab".repeat(32);
        let expected = expected_difficulty(&base);
        assert!(!DependencyEvidenceCache::default()
            .parent_has_dependency_evidence(&base, None, &parent));

        let valid = orphan_child(&base, &parent, expected, true);
        let state = with_orphan(base.clone(), &parent, valid);
        assert!(DependencyEvidenceCache::default()
            .parent_has_dependency_evidence(&state, None, &parent));
        // Evidence is per parent: another parent is not backed by it.
        assert!(
            !DependencyEvidenceCache::default().parent_has_dependency_evidence(
                &state,
                None,
                &"cd".repeat(32)
            )
        );

        let invalid = orphan_child(&base, &parent, expected, false);
        let state = with_orphan(base.clone(), &parent, invalid);
        assert!(!DependencyEvidenceCache::default()
            .parent_has_dependency_evidence(&state, None, &parent));
    }

    #[test]
    fn stale_local_tip_directions_are_as_documented() {
        // Network difficulty rose 2^8 above an older, easier local
        // expectation: honest children pass, and so does a child at the
        // easier local difficulty (the floor is more permissive relative to
        // the network, not stricter).
        let local = HARD_EXPECTED_BITS;
        let network = shifted_bits(local, true, 8);
        assert!(difficulty_meets_floor(local, network));
        assert!(difficulty_meets_floor(local, local));
        assert!(difficulty_meets_floor(
            local,
            shifted_bits(local, false, DEPENDENCY_EVIDENCE_MAX_EASIER_TARGET_SHIFT)
        ));
        // Network difficulty fell by more than 16x below the local
        // expectation: honest children miss the floor (fallback to the
        // ordinary budget).
        let network = shifted_bits(
            local,
            false,
            DEPENDENCY_EVIDENCE_MAX_EASIER_TARGET_SHIFT + 2,
        );
        assert!(!difficulty_meets_floor(local, network));
        // Fell by up to 16x: still accepted.
        let network = shifted_bits(local, false, DEPENDENCY_EVIDENCE_MAX_EASIER_TARGET_SHIFT);
        assert!(difficulty_meets_floor(local, network));
    }

    #[test]
    fn non_canonical_difficulty_and_wrong_legacy_header_version_are_not_evidence() {
        let base = init_chain_state("testnet".into());
        let parent = "ab".repeat(32);
        // Legacy small-integer encoding of a difficulty is not canonical.
        assert!(!difficulty_is_canonical(1));
        assert!(difficulty_is_canonical(CONSENSUS_POW_LIMIT_BITS));
        // 0x2000_7fff encodes the same target as canonical 0x1f7f_ff00.
        let non_canonical = 0x2000_7fff;
        assert_eq!(
            target_from_bits(non_canonical),
            target_from_bits(0x1f7f_ff00)
        );
        assert!(!difficulty_is_canonical(non_canonical));
        let mined = orphan_child(&base, &parent, non_canonical, true).header;
        assert!(validate_pow_header(&mined).is_ok());
        assert!(difficulty_meets_floor(
            CONSENSUS_POW_LIMIT_BITS,
            non_canonical
        ));
        assert!(
            !evaluate_header(&base, None, CONSENSUS_POW_LIMIT_BITS, &mined),
            "valid PoW under a non-canonical encoding is not evidence"
        );
        let mut header = orphan_child(&base, &parent, CONSENSUS_POW_LIMIT_BITS, true).header;
        assert!(evaluate_header(
            &base,
            None,
            CONSENSUS_POW_LIMIT_BITS,
            &header
        ));
        header.version = pulsedag_core::BLOCK_HEADER_VERSION_V2;
        while validate_pow_header(&header).is_err() {
            header.nonce += 1;
        }
        assert!(
            !evaluate_header(&base, None, CONSENSUS_POW_LIMIT_BITS, &header),
            "v2 header under the legacy domain"
        );
    }

    /// `count` roots whose only orphan has no evidence, sorted before a root
    /// with an evidence-backed orphan. Returns the state, sorted roots and the
    /// legitimate root.
    fn crowded_roots(count: usize) -> (ChainState, Vec<String>, String) {
        let base = init_chain_state("testnet".into());
        let template = orphan_child(&base, &"00".repeat(32), CONSENSUS_POW_LIMIT_BITS, false);
        let mut state = base.clone();
        let mut roots = Vec::new();
        for index in 0..count {
            let root = format!("{index:064x}");
            let mut child = template.clone();
            child.header.parents = vec![root.clone()];
            child.header.timestamp += index as u64 + 1;
            while validate_pow_header(&child.header).is_ok() {
                child.header.nonce += 1;
            }
            child.hash = compute_block_hash(&child.header);
            state = with_orphan(state, &root, child);
            roots.push(root);
        }
        let legitimate = "ff".repeat(32);
        let valid = orphan_child(&base, &legitimate, CONSENSUS_POW_LIMIT_BITS, true);
        state = with_orphan(state, &legitimate, valid);
        roots.push(legitimate.clone());
        roots.sort();
        (state, roots, legitimate)
    }

    #[test]
    fn recovery_scan_work_is_bounded_per_call_and_reaches_a_legitimate_root() {
        let invalid_roots = 3 * ORPHAN_RECOVERY_MAX_ROOTS_SCANNED_PER_TICK;
        let (state, roots, legitimate) = crowded_roots(invalid_roots);
        let mut cache = DependencyEvidenceCache::default();
        let mut cursor = OrphanRootCursor::default();
        let mut calls = 0;
        let found = loop {
            calls += 1;
            let evaluations_before = cache.evaluations;
            let selection =
                cache.select_evidence_backed_roots(&state, None, &roots, &mut cursor, 16);
            // Bounded work per call, whatever the backlog.
            assert!(selection.scanned <= ORPHAN_RECOVERY_MAX_ROOTS_SCANNED_PER_TICK);
            assert!(
                cache.evaluations - evaluations_before
                    <= ORPHAN_RECOVERY_MAX_EVALUATIONS_PER_TICK as u64
            );
            assert!(selection.selected.iter().all(|root| root == &legitimate));
            if !selection.selected.is_empty() {
                break calls;
            }
            assert!(calls <= 64, "legitimate root never reached");
        };
        // One uncached evaluation per invalid root, 64 per call: the scan
        // reaches the legitimate root once every invalid one was evaluated.
        assert_eq!(
            found,
            invalid_roots.div_ceil(ORPHAN_RECOVERY_MAX_EVALUATIONS_PER_TICK) + 1
        );
    }

    /// One root with `count` orphan children without evidence plus one
    /// evidence-backed child that sorts after all of them.
    fn crowded_children(count: usize) -> (ChainState, String, String) {
        let base = init_chain_state("testnet".into());
        let root = "ee".repeat(32);
        let template = orphan_child(&base, &root, CONSENSUS_POW_LIMIT_BITS, false);
        let mut state = base.clone();
        let mut valid = orphan_child(&base, &root, CONSENSUS_POW_LIMIT_BITS, true);
        // Re-mine until the valid child sorts after every invalid one.
        let mut invalid = Vec::new();
        for index in 0..count {
            let mut child = template.clone();
            child.header.timestamp += index as u64 + 1;
            while validate_pow_header(&child.header).is_ok() {
                child.header.nonce += 1;
            }
            child.hash = compute_block_hash(&child.header);
            invalid.push(child);
        }
        let highest = invalid
            .iter()
            .map(|child| child.hash.clone())
            .max()
            .unwrap_or_default();
        let mut bump = 0;
        while valid.hash <= highest {
            bump += 1;
            let mut header = valid.header.clone();
            header.timestamp += 1_000_000 + bump;
            let (mined, accepted, _, _) = mine_header(header, 10_000_000);
            assert!(accepted);
            valid = Block {
                hash: compute_block_hash(&mined),
                header: mined,
                transactions: Vec::new(),
            };
        }
        for child in invalid {
            state = with_orphan(state, &root, child);
        }
        let valid_hash = valid.hash.clone();
        state = with_orphan(state, &root, valid);
        (state, root, valid_hash)
    }

    #[test]
    fn recovery_scan_resumes_inside_a_root_even_when_the_cache_is_cleared() {
        let children = 300;
        let (state, root, _) = crowded_children(children);
        let roots = vec![root.clone()];
        let mut cache = DependencyEvidenceCache::default();
        let mut cursor = OrphanRootCursor::default();
        let mut calls = 0;
        loop {
            calls += 1;
            // Simulate eviction of everything evaluated so far: progress must
            // come from the cursor, not from cached results.
            cache.results.clear();
            cache.order.clear();
            let selection =
                cache.select_evidence_backed_roots(&state, None, &roots, &mut cursor, 16);
            assert!(selection.child_lookups <= ORPHAN_RECOVERY_MAX_CHILD_LOOKUPS_PER_ROOT);
            if selection.selected == vec![root.clone()] {
                break;
            }
            assert!(selection.selected.is_empty());
            assert!(calls <= children, "no progress through the root's children");
        }
        // Eight uncached evaluations per visit: every visit advances.
        assert_eq!(
            calls,
            (children + 1).div_ceil(MAX_UNCACHED_EVALUATIONS_PER_QUERY)
        );
    }

    #[test]
    fn recovery_scan_bounds_cached_child_lookups_per_call() {
        let (state, roots, _) = crowded_roots(ORPHAN_RECOVERY_MAX_ROOTS_SCANNED_PER_TICK * 2);
        let mut cache = DependencyEvidenceCache::default();
        let mut warm = OrphanRootCursor::default();
        for _ in 0..40 {
            cache.select_evidence_backed_roots(&state, None, &roots, &mut warm, usize::MAX);
        }
        let evaluations = cache.evaluations;
        let mut cursor = OrphanRootCursor::default();
        for _ in 0..4 {
            let selection =
                cache.select_evidence_backed_roots(&state, None, &roots, &mut cursor, usize::MAX);
            assert!(selection.child_lookups <= ORPHAN_RECOVERY_MAX_CHILD_LOOKUPS_PER_TICK);
            assert!(selection.scanned <= ORPHAN_RECOVERY_MAX_ROOTS_SCANNED_PER_TICK);
        }
        // Everything was cached: no new PoW work.
        assert_eq!(cache.evaluations, evaluations);
    }

    #[test]
    fn recovery_scan_resets_child_positions_when_expected_bits_change() {
        let (state, root, _) = crowded_children(40);
        let roots = vec![root.clone()];
        let mut cache = DependencyEvidenceCache::default();
        let mut cursor = OrphanRootCursor::default();
        let bits = expected_difficulty(&state);
        cache.select_evidence_backed_roots_at(&state, None, bits, &roots, &mut cursor, 1);
        assert!(cursor.child_progress.contains_key(&root));
        cache.select_evidence_backed_roots_at(
            &state,
            None,
            HARD_EXPECTED_BITS,
            &roots,
            &mut cursor,
            1,
        );
        // The new target restarted the root from its first child.
        assert_eq!(cursor.expected_bits, Some(HARD_EXPECTED_BITS));
        let progress = cursor.child_progress.get(&root).cloned();
        let first_children: Vec<String> = state.orphan_parent_index[&root]
            .iter()
            .take(MAX_UNCACHED_EVALUATIONS_PER_QUERY)
            .cloned()
            .collect();
        assert_eq!(progress.as_ref(), first_children.last());
    }

    #[test]
    fn recovery_scan_resumes_and_wraps_so_every_root_is_inspected() {
        let (state, roots, legitimate) = crowded_roots(40);
        let mut cache = DependencyEvidenceCache::default();
        // Warm the cache so the scan is limited by roots, not evaluations.
        let mut warm = OrphanRootCursor::default();
        for _ in 0..4 {
            cache.select_evidence_backed_roots(&state, None, &roots, &mut warm, usize::MAX);
        }
        // With everything cached, one call inspects every root once and
        // selects the legitimate one; later calls keep finding it.
        let mut cursor = OrphanRootCursor::default();
        for _ in 0..3 {
            let selection =
                cache.select_evidence_backed_roots(&state, None, &roots, &mut cursor, usize::MAX);
            assert_eq!(selection.scanned, roots.len());
            assert_eq!(selection.selected, vec![legitimate.clone()]);
            assert_eq!(selection.skipped_without_evidence, 40);
            assert!(!selection.budget_exhausted);
        }
        // A limit of one stops right after the legitimate root; the next call
        // resumes after it and wraps around to it again.
        let mut cursor = OrphanRootCursor::default();
        let first = cache.select_evidence_backed_roots(&state, None, &roots, &mut cursor, 1);
        assert_eq!(first.selected, vec![legitimate.clone()]);
        let second = cache.select_evidence_backed_roots(&state, None, &roots, &mut cursor, 1);
        assert_eq!(second.selected, vec![legitimate]);
        assert_eq!(second.scanned, roots.len());
    }

    #[test]
    fn index_entries_must_match_the_child_header_parents() {
        let base = init_chain_state("testnet".into());
        let listed = "ab".repeat(32);
        let other = "cd".repeat(32);
        // A valid child of `listed`, indexed (inconsistently) under `other`.
        let child = orphan_child(&base, &listed, CONSENSUS_POW_LIMIT_BITS, true);
        let mut state = base;
        state
            .orphan_parent_index
            .entry(other.clone())
            .or_default()
            .insert(child.hash.clone());
        state.orphan_blocks.insert(child.hash.clone(), child);
        assert!(!DependencyEvidenceCache::default()
            .parent_has_dependency_evidence(&state, None, &other));
    }

    #[test]
    fn repeated_queries_hit_the_cache_and_uncached_work_is_bounded() {
        let base = init_chain_state("testnet".into());
        let parent = "ab".repeat(32);
        let mut state = base.clone();
        // More invalid children than one query may evaluate.
        for nonce_seed in 0..(MAX_UNCACHED_EVALUATIONS_PER_QUERY as u64 + 4) {
            let mut child = orphan_child(&base, &parent, CONSENSUS_POW_LIMIT_BITS, false);
            child.header.timestamp += nonce_seed;
            while validate_pow_header(&child.header).is_ok() {
                child.header.nonce += 1;
            }
            child.hash = compute_block_hash(&child.header);
            state = with_orphan(state, &parent, child);
        }
        let mut cache = DependencyEvidenceCache::default();
        assert!(!cache.parent_has_dependency_evidence(&state, None, &parent));
        assert_eq!(cache.evaluations, MAX_UNCACHED_EVALUATIONS_PER_QUERY as u64);
        assert_eq!(cache.budget_exhausted, 1);
        // The next query reuses cached results and evaluates the rest.
        assert!(!cache.parent_has_dependency_evidence(&state, None, &parent));
        assert_eq!(
            cache.evaluations,
            MAX_UNCACHED_EVALUATIONS_PER_QUERY as u64 + 4
        );
        assert_eq!(cache.cache_hits, MAX_UNCACHED_EVALUATIONS_PER_QUERY as u64);
        // Fully cached now: no new evaluations.
        assert!(!cache.parent_has_dependency_evidence(&state, None, &parent));
        assert_eq!(
            cache.evaluations,
            MAX_UNCACHED_EVALUATIONS_PER_QUERY as u64 + 4
        );

        // A different local expected difficulty is a different cache key.
        let mut cache2 = DependencyEvidenceCache::default();
        let valid = orphan_child(&base, &parent, CONSENSUS_POW_LIMIT_BITS, true);
        let state = with_orphan(
            base,
            &"ef".repeat(32),
            Block {
                header: {
                    let mut h = valid.header.clone();
                    h.parents = vec!["ef".repeat(32)];
                    h
                },
                ..valid
            },
        );
        let _ = cache2.parent_has_dependency_evidence_at(
            &state,
            None,
            CONSENSUS_POW_LIMIT_BITS,
            &"ef".repeat(32),
        );
        let _ = cache2.parent_has_dependency_evidence_at(
            &state,
            None,
            HARD_EXPECTED_BITS,
            &"ef".repeat(32),
        );
        assert_eq!(cache2.evaluations, 2);
    }

    fn pending_children(base: &ChainState, parent: &str, count: u64) -> Vec<Block> {
        let expected = expected_difficulty(base);
        let template = orphan_child(base, parent, expected, false);
        (0..count)
            .map(|seed| {
                let mut child = template.clone();
                child.header.timestamp += seed + 1;
                while validate_pow_header(&child.header).is_ok() {
                    child.header.nonce += 1;
                }
                child.hash = compute_block_hash(&child.header);
                child
            })
            .collect()
    }

    const BUDGET: usize = MAX_READINESS_EVALUATIONS_PER_SECOND;

    #[test]
    fn readiness_classification_separates_verified_invalid_and_deferred() {
        let base = init_chain_state("testnet".into());
        let parent = "ab".repeat(32);
        let valid = orphan_child(&base, &parent, expected_difficulty(&base), true);
        let invalid = pending_children(&base, &parent, BUDGET as u64 + 4);

        let mut cache = DependencyEvidenceCache::default();
        assert_eq!(
            cache.classify_pending(&base, None, 100, std::iter::empty()),
            PendingEvidenceCounts::default()
        );

        // A valid block after more uncached blocks than the budget allows is
        // deferred, not invalid, and still counts as possible recovery.
        let pending: Vec<&Block> = invalid.iter().chain(std::iter::once(&valid)).collect();
        let first = cache.classify_pending(&base, None, 100, pending.iter().copied());
        assert_eq!(first.raw, BUDGET + 5);
        assert_eq!(first.verified, 0);
        assert_eq!(first.invalid, BUDGET);
        assert_eq!(first.deferred, 5);
        assert_eq!(first.possible_recovery(), 5);
        assert_eq!(cache.evaluations, BUDGET as u64);

        // The budget is per second, shared across calls: within the same
        // second nothing new is evaluated.
        let same_second = cache.classify_pending(&base, None, 100, pending.iter().copied());
        assert_eq!(same_second, first);

        // The next second evaluates the rest: cached results cost nothing.
        let second = cache.classify_pending(&base, None, 101, pending.iter().copied());
        assert_eq!(
            second,
            PendingEvidenceCounts {
                raw: BUDGET + 5,
                verified: 1,
                invalid: BUDGET + 4,
                deferred: 0,
                resolved: 0,
            }
        );
        assert_eq!(second.possible_recovery(), 1);

        // Without the valid block, only proven-invalid blocks remain: no
        // possible recovery, so they cannot hold readiness.
        let third = cache.classify_pending(&base, None, 101, invalid.iter());
        assert_eq!(third.possible_recovery(), 0);
        assert_eq!(third.invalid, BUDGET + 4);
    }

    #[test]
    fn classification_progress_is_bounded_and_independent_of_order() {
        let base = init_chain_state("testnet".into());
        let parent = "cd".repeat(32);
        let invalid = pending_children(&base, &parent, 2 * BUDGET as u64 + 1);
        for reversed in [false, true] {
            let mut order: Vec<&Block> = invalid.iter().collect();
            if reversed {
                order.reverse();
            }
            let mut cache = DependencyEvidenceCache::default();
            let mut seconds = 0u64;
            loop {
                seconds += 1;
                let counts = cache.classify_pending(&base, None, seconds, order.iter().copied());
                assert!(cache.evaluations <= seconds * BUDGET as u64);
                if counts.deferred == 0 {
                    assert_eq!(counts.possible_recovery(), 0);
                    break;
                }
                assert!(seconds <= 3, "no progress");
            }
            assert_eq!(seconds as usize, invalid.len().div_ceil(BUDGET));
        }
    }

    #[test]
    fn expected_difficulty_change_reclassifies_conservatively() {
        let base = init_chain_state("testnet".into());
        let parent = "ef".repeat(32);
        let invalid = pending_children(&base, &parent, BUDGET as u64 + 2);
        let mut cache = DependencyEvidenceCache::default();
        let mut now = 1;
        while cache
            .classify_pending(&base, None, now, invalid.iter())
            .deferred
            > 0
        {
            now += 1;
        }
        // A new expected difficulty is a new cache key: results are unknown
        // again until re-evaluated, and unknown counts as possible recovery.
        now += 1;
        let counts =
            cache.classify_pending_at(&base, None, HARD_EXPECTED_BITS, now, invalid.iter());
        assert_eq!(counts.deferred, 2);
        assert_eq!(counts.possible_recovery(), 2);
        assert_eq!(counts.invalid, BUDGET);
    }

    #[test]
    fn pending_entries_waiting_for_nothing_do_not_hold_readiness() {
        let base = init_chain_state("testnet".into());
        let parent = "ab".repeat(32);
        let valid = orphan_child(&base, &parent, expected_difficulty(&base), true);
        let mut cache = DependencyEvidenceCache::default();
        assert_eq!(
            cache
                .classify_pending(&base, None, 1, std::iter::once(&valid))
                .possible_recovery(),
            1
        );

        // Imported into the DAG (as fast sync does) while still listed as
        // pending: waits for nothing.
        let mut imported = base.clone();
        imported
            .dag
            .blocks
            .insert(valid.hash.clone(), valid.clone());
        let counts = cache.classify_pending(&imported, None, 2, std::iter::once(&valid));
        assert_eq!((counts.raw, counts.resolved), (1, 1));
        assert_eq!(counts.possible_recovery(), 0);

        // Its missing parent arrived: waits for nothing either.
        let mut with_parent = base.clone();
        let mut parent_block = valid.clone();
        parent_block.hash = parent.clone();
        with_parent.dag.blocks.insert(parent.clone(), parent_block);
        let counts = cache.classify_pending(&with_parent, None, 3, std::iter::once(&valid));
        assert_eq!(counts.resolved, 1);
        assert_eq!(counts.possible_recovery(), 0);
    }

    #[test]
    fn cache_is_bounded() {
        let mut cache = DependencyEvidenceCache::default();
        for i in 0..(MAX_DEPENDENCY_EVIDENCE_CACHE_ENTRIES + 10) {
            cache.insert(
                EvidenceKey {
                    header_digest: format!("{i:064x}"),
                    domain: "legacy-v1".into(),
                    expected_bits: 1,
                },
                false,
            );
        }
        assert_eq!(cache.len(), MAX_DEPENDENCY_EVIDENCE_CACHE_ENTRIES);
        assert_eq!(cache.order.len(), MAX_DEPENDENCY_EVIDENCE_CACHE_ENTRIES);
    }
}

//! Which gossip messages this node may forward (#1757).
//!
//! Gossipsub holds every message until the application reports a verdict
//! (`validate_messages`). A message this node dropped (shed at its budget,
//! rate-limited, malformed, a duplicate) is not forwarded, so a saturated node
//! no longer relays the flood it sheds to its honest neighbours.
//!
//! Recovery is multi-hop: a GetBlock can cross this node on its way to the
//! holder, and the BlockData answer comes back the same way. This node did not
//! ask for that answer, so dispatch drops it (unknown request or shed at the
//! budget). Forwarding nothing that was dropped would cut that path. So this
//! node remembers the GetBlock requests it saw in transit and forwards exactly
//! one well-formed answer to each, even when it drops the answer itself.
//! Unrequested BlockData cannot use this path: without a matching transit
//! request it is withheld like any other dropped message.

use std::{
    cell::Cell,
    collections::{HashMap, VecDeque},
};

thread_local! {
    /// Set when the dispatch running on this thread drops what it handles.
    static DISPATCH_DROPPED: Cell<bool> = const { Cell::new(false) };
}

/// Mark the message being dispatched on this thread as dropped.
pub(crate) fn note_dispatch_drop() {
    DISPATCH_DROPPED.with(|dropped| dropped.set(true));
}

pub(crate) fn reset_dispatch_drop() {
    DISPATCH_DROPPED.with(|dropped| dropped.set(false));
}

pub(crate) fn take_dispatch_drop() -> bool {
    DISPATCH_DROPPED.with(|dropped| dropped.replace(false))
}

/// Transit requests remembered at once. Request IDs are sender-chosen, so the
/// set is bounded and the oldest entry is evicted first.
pub(crate) const TRANSIT_GETBLOCK_CAPACITY: usize = 1_024;
/// How long a transit request stays answerable, in seconds.
pub(crate) const TRANSIT_GETBLOCK_TTL_SECS: u64 = 30;
/// Longest request ID remembered; longer values are not recorded. Production
/// IDs (`getblock:{peer}:{hash}:{sent_at}:{sequence}`) are about 140 to 170
/// bytes; the bound leaves ample room and keeps the table near 1 MiB at most.
const TRANSIT_REQUEST_ID_MAX_BYTES: usize = 512;
/// Longest block hash remembered (the announcement-hash bound).
const TRANSIT_HASH_MAX_BYTES: usize = 128;

/// A GetBlock seen in transit: peer-addressed requests by request ID,
/// requested hash and requested responder; generic broadcast requests by
/// block hash. The peer-addressed key mirrors what the requester checks
/// (`classify_block_data_correlation`), so an answer the requester would
/// reject (another block, another responder) cannot consume it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum TransitGetBlock {
    RequestId {
        request_id: String,
        hash: String,
        responder: String,
    },
    Hash(String),
}

impl TransitGetBlock {
    fn bounded(self) -> Option<Self> {
        let hash_ok = |hash: &str| !hash.is_empty() && hash.len() <= TRANSIT_HASH_MAX_BYTES;
        let ok = match &self {
            Self::RequestId {
                request_id,
                hash,
                responder,
            } => {
                !request_id.is_empty()
                    && request_id.len() <= TRANSIT_REQUEST_ID_MAX_BYTES
                    && hash_ok(hash)
                    && !responder.is_empty()
                    && responder.len() <= TRANSIT_HASH_MAX_BYTES
            }
            Self::Hash(hash) => hash_ok(hash),
        };
        ok.then_some(self)
    }
}

#[derive(Debug, Default)]
pub(crate) struct TransitGetBlocks {
    /// Insertion order with the time each entry was recorded.
    order: VecDeque<(TransitGetBlock, u64)>,
    /// Live keys and the time their current entry was recorded. A key that
    /// was consumed and recorded again leaves an older queue entry behind;
    /// the time tells the two apart.
    live: HashMap<TransitGetBlock, u64>,
    pub(crate) recorded_total: u64,
    pub(crate) evicted_total: u64,
}

impl TransitGetBlocks {
    fn expire(&mut self, now: u64) {
        while let Some((key, recorded_at)) = self.order.front() {
            let current = self.live.get(key) == Some(recorded_at);
            let stale = now.saturating_sub(*recorded_at) >= TRANSIT_GETBLOCK_TTL_SECS;
            if current && !stale {
                break;
            }
            if let Some((key, recorded_at)) = self.order.pop_front() {
                if current && self.live.get(&key) == Some(&recorded_at) {
                    self.live.remove(&key);
                }
            }
        }
    }

    /// Remember a request that crossed this node. Re-recording a live key
    /// keeps its original expiry.
    pub(crate) fn record(&mut self, key: TransitGetBlock, now: u64) {
        let Some(key) = key.bounded() else {
            return;
        };
        self.expire(now);
        if self.live.contains_key(&key) {
            return;
        }
        while self.live.len() >= TRANSIT_GETBLOCK_CAPACITY {
            let Some((oldest, recorded_at)) = self.order.pop_front() else {
                break;
            };
            if self.live.get(&oldest) == Some(&recorded_at) {
                self.live.remove(&oldest);
                self.evicted_total = self.evicted_total.saturating_add(1);
            }
        }
        if self.order.len() >= 4 * TRANSIT_GETBLOCK_CAPACITY {
            // Consumed entries wait behind a live one; drop them so the queue
            // stays bounded under record/answer churn.
            let live = &self.live;
            self.order
                .retain(|(key, recorded_at)| live.get(key) == Some(recorded_at));
        }
        self.live.insert(key.clone(), now);
        self.order.push_back((key, now));
        self.recorded_total = self.recorded_total.saturating_add(1);
    }

    /// Consume the transit request an answer belongs to. One answer per
    /// request: later copies, or other blocks for the same key, are withheld.
    pub(crate) fn take(&mut self, key: &TransitGetBlock, now: u64) -> bool {
        self.expire(now);
        self.live.remove(key).is_some()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.live.len()
    }

    #[cfg(test)]
    fn queued(&self) -> usize {
        self.order.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(value: &str) -> TransitGetBlock {
        TransitGetBlock::RequestId {
            request_id: value.into(),
            hash: "h".into(),
            responder: "holder".into(),
        }
    }

    #[test]
    fn one_answer_per_transit_request() {
        let mut transit = TransitGetBlocks::default();
        transit.record(id("r1"), 100);
        assert!(transit.take(&id("r1"), 101));
        assert!(!transit.take(&id("r1"), 101));
        assert!(!transit.take(&id("never-seen"), 101));
    }

    #[test]
    fn transit_requests_expire() {
        let mut transit = TransitGetBlocks::default();
        transit.record(TransitGetBlock::Hash("h".into()), 100);
        assert!(!transit.take(
            &TransitGetBlock::Hash("h".into()),
            100 + TRANSIT_GETBLOCK_TTL_SECS
        ));
        transit.record(TransitGetBlock::Hash("h".into()), 200);
        assert!(transit.take(
            &TransitGetBlock::Hash("h".into()),
            200 + TRANSIT_GETBLOCK_TTL_SECS - 1
        ));
    }

    #[test]
    fn the_set_is_bounded_and_evicts_the_oldest() {
        let mut transit = TransitGetBlocks::default();
        for n in 0..TRANSIT_GETBLOCK_CAPACITY + 10 {
            transit.record(id(&format!("r{n}")), 100);
        }
        assert_eq!(transit.len(), TRANSIT_GETBLOCK_CAPACITY);
        assert_eq!(transit.evicted_total, 10);
        assert!(!transit.take(&id("r0"), 100));
        assert!(transit.take(&id(&format!("r{}", TRANSIT_GETBLOCK_CAPACITY + 9)), 100));
    }

    #[test]
    fn empty_and_oversized_keys_are_not_recorded() {
        let mut transit = TransitGetBlocks::default();
        transit.record(id(""), 100);
        transit.record(id(&"x".repeat(TRANSIT_REQUEST_ID_MAX_BYTES + 1)), 100);
        transit.record(TransitGetBlock::Hash(String::new()), 100);
        transit.record(
            TransitGetBlock::Hash("h".repeat(TRANSIT_HASH_MAX_BYTES + 1)),
            100,
        );
        assert_eq!(transit.len(), 0);
        transit.record(id(&"x".repeat(TRANSIT_REQUEST_ID_MAX_BYTES)), 100);
        assert_eq!(transit.len(), 1);
    }

    #[test]
    fn production_request_ids_are_recorded() {
        // Longest production shape: 52-character peer ID, 64-hex hash,
        // 10-digit timestamp and a 20-digit sequence.
        let hash = "ab".repeat(32);
        let request_id = crate::getblock::peer_addressed_getblock_local_request_id(
            &"12D3KooW".repeat(7)[..52],
            &hash,
            1_800_000_000,
            u64::MAX,
        );
        assert!(request_id.len() > 128, "{}", request_id.len());
        let key = TransitGetBlock::RequestId {
            request_id,
            hash,
            responder: "12D3KooW".repeat(7)[..52].to_string(),
        };
        let mut transit = TransitGetBlocks::default();
        transit.record(key.clone(), 100);
        assert!(transit.take(&key, 100));
    }

    #[test]
    fn an_answer_the_requester_would_reject_does_not_consume_the_request() {
        let mut transit = TransitGetBlocks::default();
        let key = |hash: &str, responder: &str| TransitGetBlock::RequestId {
            request_id: "r".into(),
            hash: hash.into(),
            responder: responder.into(),
        };
        transit.record(key("asked", "holder"), 100);
        assert!(!transit.take(&key("other", "holder"), 100));
        assert!(!transit.take(&key("asked", "someone-else"), 100));
        assert!(transit.take(&key("asked", "holder"), 100));
    }

    #[test]
    fn a_consumed_key_does_not_leave_a_stale_queue_entry_behind() {
        let mut transit = TransitGetBlocks::default();
        transit.record(id("a"), 100);
        assert!(transit.take(&id("a"), 100));
        // Re-recording after consumption opens exactly one new answer.
        transit.record(id("a"), 105);
        assert!(transit.take(&id("a"), 106));
        assert!(!transit.take(&id("a"), 106));
    }

    #[test]
    fn record_and_answer_churn_keeps_the_queue_bounded() {
        let mut transit = TransitGetBlocks::default();
        // One long-lived entry at the front, then heavy churn behind it.
        transit.record(id("pinned"), 100);
        for n in 0..20 * TRANSIT_GETBLOCK_CAPACITY {
            let key = id(&format!("c{n}"));
            transit.record(key.clone(), 100);
            assert!(transit.take(&key, 100));
        }
        assert!(transit.queued() <= 4 * TRANSIT_GETBLOCK_CAPACITY + 1);
        assert!(transit.take(&id("pinned"), 100));
    }

    #[test]
    fn an_old_queue_entry_never_expires_a_newer_record_of_the_same_key() {
        let mut transit = TransitGetBlocks::default();
        transit.record(id("a"), 100);
        assert!(transit.take(&id("a"), 101));
        transit.record(id("a"), 120);
        // The first entry (recorded at 100) is stale at 131; the live one
        // (recorded at 120) is not, and must survive.
        assert!(transit.take(&id("a"), 131));
    }
}

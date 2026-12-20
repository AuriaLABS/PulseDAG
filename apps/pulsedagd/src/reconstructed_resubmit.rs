//! Resubmission of compact-relay blocks that the inbound budget shed.
//!
//! A reconstructed compact block is reinjected through the ordinary inbound
//! block path, so it is subject to the network-wide unique-block budget.
//! When that budget is exhausted (for example by a flood of junk blocks) the
//! honest block is dropped without being marked seen, but the compact
//! session already counts it as reconstructed and the sender will not send
//! it again. Nothing would bring it back until a stagnation reconcile.
//!
//! This queue keeps each submitted block until the daemon sees it arrive as
//! an inbound block (whatever validation then decides). Until then it is
//! resubmitted at most once per second, through the same budgeted path, for
//! a bounded time. Nothing here bypasses the budget: a resubmission competes
//! for the next window like any other block.

use std::collections::VecDeque;

use pulsedag_core::types::Block;

/// Blocks kept awaiting delivery; the oldest is dropped beyond this.
pub const MAX_RECONSTRUCTED_RESUBMITS: usize = 64;
/// How long a shed block is resubmitted before giving up; sync recovery
/// remains the backstop.
pub const RECONSTRUCTED_RESUBMIT_TTL_SECS: u64 = 30;

#[derive(Debug, Clone)]
struct Entry {
    peer: String,
    block: Block,
    first_submitted_unix: u64,
    last_submitted_unix: u64,
}

#[derive(Debug, Clone)]
pub struct ReconstructedResubmitQueue {
    entries: VecDeque<Entry>,
    max_entries: usize,
    ttl_secs: u64,
    resubmitted_total: u64,
    expired_total: u64,
}

impl Default for ReconstructedResubmitQueue {
    fn default() -> Self {
        Self::new(MAX_RECONSTRUCTED_RESUBMITS, RECONSTRUCTED_RESUBMIT_TTL_SECS)
    }
}

impl ReconstructedResubmitQueue {
    pub fn new(max_entries: usize, ttl_secs: u64) -> Self {
        Self {
            entries: VecDeque::new(),
            max_entries: max_entries.max(1),
            ttl_secs,
            resubmitted_total: 0,
            expired_total: 0,
        }
    }

    /// A reconstructed block was handed to the inbound path.
    pub fn note_submitted(&mut self, peer: &str, block: &Block, now_unix: u64) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.block.hash == block.hash) {
            entry.last_submitted_unix = now_unix;
            return;
        }
        if self.entries.len() >= self.max_entries {
            self.entries.pop_front();
        }
        self.entries.push_back(Entry {
            peer: peer.to_string(),
            block: block.clone(),
            first_submitted_unix: now_unix,
            last_submitted_unix: now_unix,
        });
    }

    /// The block reached the daemon as an inbound block: it was not shed.
    pub fn note_delivered(&mut self, hash: &str) {
        self.entries.retain(|entry| entry.block.hash != hash);
    }

    /// Blocks to resubmit now: undelivered, submitted in an earlier second
    /// (an earlier budget window) and not yet expired. Expired entries are
    /// dropped.
    pub fn take_due(&mut self, now_unix: u64) -> Vec<(String, Block)> {
        let ttl = self.ttl_secs;
        let before = self.entries.len();
        self.entries
            .retain(|entry| now_unix.saturating_sub(entry.first_submitted_unix) < ttl);
        self.expired_total = self
            .expired_total
            .saturating_add((before - self.entries.len()) as u64);
        let mut due = Vec::new();
        for entry in self.entries.iter_mut() {
            if now_unix > entry.last_submitted_unix {
                entry.last_submitted_unix = now_unix;
                due.push((entry.peer.clone(), entry.block.clone()));
            }
        }
        self.resubmitted_total = self.resubmitted_total.saturating_add(due.len() as u64);
        due
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn resubmitted_total(&self) -> u64 {
        self.resubmitted_total
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn expired_total(&self) -> u64 {
        self.expired_total
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulsedag_core::types::BlockHeader;

    fn block(hash: &str) -> Block {
        Block {
            hash: hash.to_string(),
            header: BlockHeader {
                version: 1,
                parents: vec![],
                timestamp: 0,
                difficulty: 1,
                nonce: 0,
                merkle_root: "m".into(),
                state_root: "s".into(),
                blue_score: 0,
                height: 0,
            },
            transactions: vec![],
        }
    }

    #[test]
    fn shed_block_is_resubmitted_once_per_later_second_until_delivered() {
        let mut queue = ReconstructedResubmitQueue::new(8, 30);
        queue.note_submitted("miner", &block("h"), 100);
        // Same second: the window that shed it is still current.
        assert!(queue.take_due(100).is_empty());
        let due = queue.take_due(101);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].0, "miner");
        assert_eq!(due[0].1.hash, "h");
        assert!(queue.take_due(101).is_empty());
        assert_eq!(queue.take_due(102).len(), 1);
        queue.note_delivered("h");
        assert!(queue.take_due(103).is_empty());
        assert!(queue.is_empty());
        assert_eq!(queue.resubmitted_total(), 2);
    }

    #[test]
    fn delivered_block_is_never_resubmitted() {
        let mut queue = ReconstructedResubmitQueue::new(8, 30);
        queue.note_submitted("miner", &block("h"), 100);
        queue.note_delivered("h");
        assert!(queue.take_due(105).is_empty());
    }

    #[test]
    fn entries_expire_and_are_bounded() {
        let mut queue = ReconstructedResubmitQueue::new(2, 30);
        queue.note_submitted("p", &block("a"), 100);
        queue.note_submitted("p", &block("b"), 100);
        queue.note_submitted("p", &block("c"), 100);
        assert_eq!(queue.len(), 2);
        let hashes: Vec<_> = queue
            .take_due(101)
            .into_iter()
            .map(|(_, b)| b.hash)
            .collect();
        assert_eq!(hashes, vec!["b".to_string(), "c".to_string()]);
        assert!(queue.take_due(130).is_empty());
        assert!(queue.is_empty());
        assert_eq!(queue.expired_total(), 2);
    }

    #[test]
    fn resubmitting_the_same_hash_does_not_duplicate_it() {
        let mut queue = ReconstructedResubmitQueue::new(8, 30);
        queue.note_submitted("p", &block("h"), 100);
        queue.note_submitted("p", &block("h"), 101);
        assert_eq!(queue.len(), 1);
        assert!(queue.take_due(101).is_empty());
        assert_eq!(queue.take_due(102).len(), 1);
    }
}

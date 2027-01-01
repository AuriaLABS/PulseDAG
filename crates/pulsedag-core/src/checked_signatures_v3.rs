//! Spends of native v3 whose hybrid signatures a node has verified before.
//!
//! A node meets the same spend several times: when it arrives, in every mining template
//! that holds it, in the accepted block, and again whenever that block takes another
//! place in the order. Both signatures of each input always give the same answer for the
//! same bytes, so one verification is enough. Everything that depends on the state is
//! still checked each time: ownership, conservation, identity and provenance.
//!
//! Only successes are remembered, by a digest of everything the verification reads. A
//! spend with another witness, chain or genesis has another digest. Nothing here is
//! consensus: forgetting only costs time.

use std::{
    collections::HashSet,
    sync::{Mutex, PoisonError},
};

use sha3::{Digest, Sha3_256};

use crate::types::Transaction;

/// Verified spends in each of the two halves: four minutes of full blocks.
const HALF: usize = 65_536;

/// What one verification reads. Only [`CheckedSignaturesV3::key`] makes one.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct CheckedKey([u8; 32]);

/// A bounded memory of verified spends, for one node and shared by its parts.
pub struct CheckedSignaturesV3 {
    half: usize,
    /// The newer and the older half. A full newer half replaces the older one.
    halves: Mutex<[HashSet<CheckedKey>; 2]>,
}

impl std::fmt::Debug for CheckedSignaturesV3 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CheckedSignaturesV3")
    }
}

impl Default for CheckedSignaturesV3 {
    fn default() -> Self {
        Self::with_half(HALF)
    }
}

impl CheckedSignaturesV3 {
    fn with_half(half: usize) -> Self {
        Self {
            half,
            halves: Mutex::default(),
        }
    }

    /// `message` is the signed one. It commits to the chain, the genesis and the whole
    /// unsigned spend.
    pub(crate) fn key(message: &[u8], tx: &Transaction) -> CheckedKey {
        let mut digest = Sha3_256::new();
        let mut part = |bytes: &[u8]| {
            digest.update((bytes.len() as u64).to_le_bytes());
            digest.update(bytes);
        };
        part(b"pulsedag/checked-signatures/v3");
        part(message);
        for input in &tx.inputs {
            part(input.public_key.as_bytes());
            part(input.signature.as_bytes());
        }
        CheckedKey(digest.finalize().into())
    }

    pub(crate) fn contains(&self, key: &CheckedKey) -> bool {
        // Every change is a single step, so a panic elsewhere leaves nothing wrong here.
        let halves = self.halves.lock().unwrap_or_else(PoisonError::into_inner);
        halves.iter().any(|half| half.contains(key))
    }

    /// Only for a spend whose signatures were all verified.
    pub(crate) fn remember(&self, key: CheckedKey) {
        let mut halves = self.halves.lock().unwrap_or_else(PoisonError::into_inner);
        if halves[0].len() >= self.half {
            halves[1] = std::mem::take(&mut halves[0]);
        }
        halves[0].insert(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_is_bounded_and_keeps_the_newest() {
        let checked = CheckedSignaturesV3::with_half(4);
        let key = |n: u8| CheckedKey([n; 32]);
        for n in 0..100 {
            assert!(!checked.contains(&key(n)));
            checked.remember(key(n));
            // At least one full half is always there.
            assert!((n.saturating_sub(4)..=n).all(|old| checked.contains(&key(old))));
            let halves = checked.halves.lock().unwrap();
            assert!(halves.iter().all(|half| half.len() <= 4));
        }
        assert!(!checked.contains(&key(0)));
    }
}

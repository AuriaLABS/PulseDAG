//! Pending hybrid spends for the accepted GD-08 state (#1466, #1601).
//!
//! The dormant pool judges one eligible view at a time. This wrapper moves it to the
//! live set of the selected tip whenever that state changes, and hands out candidates
//! for [`Gd08LedgerV3::compose_body`], best fee rate first.
//!
//! The live set decides alone. A spend that settled, or lost its coin, no longer has its
//! inputs and leaves the pool. One that a block carried without settling it, for example
//! a red block, keeps them and is offered again.
//!
//! The caller owes the state number, the authorization budget and any relay.

use std::collections::BTreeMap;

use crate::{
    gd08_ledger_v3::Gd08LedgerV3,
    hybrid_mempool_v3::{
        AttemptedAuthorizationBudgetV3, DormantHybridMempoolAdmissionV3,
        DormantHybridMempoolLimitsV3, DormantHybridMempoolRejectV3, DormantHybridMempoolV3,
    },
    tx_v3::ChainBindingV3,
    types::{Hash, Transaction},
};

/// Local policy, not consensus.
const LIMITS: DormantHybridMempoolLimitsV3 = DormantHybridMempoolLimitsV3 {
    max_entries: 4_096,
    max_total_bytes: 32 << 20,
    max_witness_variants_per_txid: 2,
};
/// Candidates offered to one block. A block holds at most 128 spends, and some
/// candidates may conflict with the blocks it merges.
const MAX_CANDIDATES: usize = 512;

pub struct Gd08MempoolV3 {
    pool: DormantHybridMempoolV3,
    /// Admissions so far. It tells whether new candidates may exist.
    admitted: u64,
    /// The pool in order of admission.
    order: BTreeMap<u64, Hash>,
}

impl Gd08MempoolV3 {
    pub fn new(binding: &ChainBindingV3) -> Result<Self, DormantHybridMempoolRejectV3> {
        Ok(Self {
            pool: DormantHybridMempoolV3::new(binding.clone(), LIMITS, 0)?,
            admitted: 0,
            order: BTreeMap::new(),
        })
    }

    pub fn len(&self) -> usize {
        self.pool.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pool.is_empty()
    }

    pub fn admitted(&self) -> u64 {
        self.admitted
    }

    /// Count all pending spends for this generation, even beyond one job's limit.
    /// Observing a temporary tip must not evict spends during a reorganization.
    pub fn pending(&self, state: u64, ledger: &Gd08LedgerV3<'_>) -> usize {
        if self.pool.epoch() == state {
            self.pool.len()
        } else {
            self.pool.eligible_count(ledger.live())
        }
    }

    /// Every held spend with its witness identity, pending or not.
    pub fn held(&self) -> impl Iterator<Item = (&str, &Transaction)> {
        self.pool.held()
    }

    /// Verify and hold one canonical spend. `state` must identify `ledger`: the same
    /// number may never name two different states.
    pub fn admit(
        &mut self,
        state: u64,
        ledger: &Gd08LedgerV3<'_>,
        wire: &[u8],
        budget: &mut AttemptedAuthorizationBudgetV3,
    ) -> Result<DormantHybridMempoolAdmissionV3, DormantHybridMempoolRejectV3> {
        self.follow(state, ledger);
        self.pool.share_checked(ledger.checked());
        let admission = self.pool.admit_wire(wire, state, ledger.live(), budget)?;
        self.admitted += 1;
        if let DormantHybridMempoolAdmissionV3::Admitted { txid, .. } = &admission {
            self.order.insert(self.admitted, txid.clone());
        }
        Ok(admission)
    }

    /// Up to `limit` pending spends that came after admission `since`, oldest first, each
    /// with its admission. A peer that takes them all and asks again misses none.
    pub fn pending_since(
        &mut self,
        state: u64,
        ledger: &Gd08LedgerV3<'_>,
        since: u64,
        limit: usize,
    ) -> Result<Vec<(u64, Transaction)>, DormantHybridMempoolRejectV3> {
        self.follow(state, ledger);
        let pool: BTreeMap<_, _> = self
            .pool
            .by_fee_rate(state)?
            .into_iter()
            .map(|spend| (&spend.txid, spend))
            .collect();
        let after = self.order.range(since.saturating_add(1)..);
        Ok(after
            .take(limit)
            .filter_map(|(admission, txid)| Some((*admission, (*pool.get(txid)?).clone())))
            .collect())
    }

    /// Spends to offer to the next block, best fee rate first.
    pub fn candidates(
        &mut self,
        state: u64,
        ledger: &Gd08LedgerV3<'_>,
    ) -> Result<Vec<Transaction>, DormantHybridMempoolRejectV3> {
        self.follow(state, ledger);
        let ranked = self.pool.by_fee_rate(state)?;
        Ok(ranked.into_iter().take(MAX_CANDIDATES).cloned().collect())
    }

    fn follow(&mut self, state: u64, ledger: &Gd08LedgerV3<'_>) {
        if self.pool.epoch() != state {
            self.pool.revalidate(state, ledger.live());
            let pool = &self.pool;
            self.order.retain(|_, txid| pool.held_wtxid(txid).is_some());
        }
    }
}

#[cfg(test)]
#[path = "gd08_mempool_v3/tests.rs"]
mod tests;

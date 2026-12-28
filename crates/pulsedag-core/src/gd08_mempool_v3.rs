//! Pending hybrid spends for the accepted GD-08 state (#1466, #1601).
//!
//! The dormant pool judges one eligible view at a time. This wrapper moves it to the
//! live set of the selected tip whenever that state changes, and hands out candidates
//! for [`Gd08LedgerV3::compose_body`], best fee rate first.
//!
//! A spend that any block of the selected order already carries leaves the pool even if
//! it did not settle there: GD-08 rule 2 lets no descendant carry the same identity
//! again. Its owner has to sign a new transaction.
//!
//! The caller owes the state number, the authorization budget and any relay.

use crate::{
    gd08_ledger_v3::Gd08LedgerV3,
    hybrid_mempool_v3::{
        AttemptedAuthorizationBudgetV3, DormantHybridMempoolAdmissionV3,
        DormantHybridMempoolLimitsV3, DormantHybridMempoolRejectV3, DormantHybridMempoolV3,
    },
    tx_v3::{compute_txid_v3, ChainBindingV3},
    tx_v3_bin::decode_transaction_v3_bin,
    types::Transaction,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gd08MempoolRejectV3 {
    /// The selected order already carries this identity, settled or not.
    AlreadyInChain,
    Pool(DormantHybridMempoolRejectV3),
}

impl From<DormantHybridMempoolRejectV3> for Gd08MempoolRejectV3 {
    fn from(reason: DormantHybridMempoolRejectV3) -> Self {
        Self::Pool(reason)
    }
}

pub struct Gd08MempoolV3 {
    binding: ChainBindingV3,
    pool: DormantHybridMempoolV3,
    /// Admissions so far. It tells whether new candidates may exist.
    admitted: u64,
}

impl Gd08MempoolV3 {
    pub fn new(binding: &ChainBindingV3) -> Result<Self, Gd08MempoolRejectV3> {
        Ok(Self {
            binding: binding.clone(),
            pool: DormantHybridMempoolV3::new(binding.clone(), LIMITS, 0)?,
            admitted: 0,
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

    /// Verify and hold one canonical spend. `state` must identify `ledger`: the same
    /// number may never name two different states.
    pub fn admit(
        &mut self,
        state: u64,
        ledger: &Gd08LedgerV3<'_>,
        wire: &[u8],
        budget: &mut AttemptedAuthorizationBudgetV3,
    ) -> Result<DormantHybridMempoolAdmissionV3, Gd08MempoolRejectV3> {
        self.follow(state, ledger);
        let decode = |error| DormantHybridMempoolRejectV3::Decode(format!("{error}"));
        let tx = decode_transaction_v3_bin(wire).map_err(decode)?;
        let txid = compute_txid_v3(&tx, &self.binding).map_err(decode)?;
        if ledger.contains_transaction(&txid) {
            return Err(Gd08MempoolRejectV3::AlreadyInChain);
        }
        let admission = self.pool.admit_wire(wire, state, ledger.live(), budget)?;
        self.admitted += 1;
        Ok(admission)
    }

    /// Spends to offer to the next block, best fee rate first.
    pub fn candidates(
        &mut self,
        state: u64,
        ledger: &Gd08LedgerV3<'_>,
    ) -> Result<Vec<Transaction>, Gd08MempoolRejectV3> {
        self.follow(state, ledger);
        let ranked = self.pool.by_fee_rate(state)?;
        Ok(ranked.into_iter().take(MAX_CANDIDATES).cloned().collect())
    }

    fn follow(&mut self, state: u64, ledger: &Gd08LedgerV3<'_>) {
        if self.pool.epoch() != state {
            self.pool.revalidate(state, ledger.live());
            self.pool
                .retain_txids(|txid| !ledger.contains_transaction(txid));
        }
    }
}

#[cfg(test)]
#[path = "gd08_mempool_v3/tests.rs"]
mod tests;

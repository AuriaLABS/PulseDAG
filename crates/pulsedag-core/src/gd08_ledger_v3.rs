//! General GD-08 monetary transition for native v3 (#1466), rules 2 to 5.
//!
//! One [`Gd08LedgerV3`] is the complete monetary state after a prefix of the canonical
//! order. [`Gd08LedgerV3::apply`] is its only transition: it authorizes the whole body
//! through `spend_authorization_v3`, settles eligible spends, advances the economic
//! ordinal, reserves subsidy plus fees and then releases newly mature rewards. It takes
//! any merge set, any number of spends and any height. There is no opening balance:
//! every atom comes from the schedule, starting at the zero-issuance genesis.
//!
//! The order of a block extends the order of its selected parent by its merge set and
//! itself. [`Gd08LedgerV3::place`] applies one position in place and returns what it
//! changed, so that a writer can move between the states of nearby blocks at the cost of
//! those changes. The state root follows them in a tree.
//!
//! The caller still owes:
//!
//! - PoW, difficulty, ancestry, GHOSTDAG coloring and the GD-08 order and roles;
//! - that every merged block was already accepted in its own view;
//! - [`Gd08LedgerV3::require_state_root`] on each block evaluated as a tip;
//! - persistence, generations and the writer lock (rule 6).
//!
//! Authorization provenance keeps every output ever created. A checkpoint moves its older
//! rows out of memory.
//!
//! No storage, runtime, RPC, P2P or startup path calls this module yet.

use std::collections::{BTreeMap, BTreeSet};
#[cfg(any(test, feature = "pulsehash-study"))]
use std::sync::Arc;

use serde::{Deserialize, Serialize};

#[cfg(any(test, feature = "pulsehash-study"))]
use crate::spend_authorization_v3::{ProvenanceStoreV3, StoredRowsV3};
use crate::{
    block_envelope_v3::{BlockEnvelopeV3, DormantNativeHybridBodyBudgetV3, HybridBodyMeterV3},
    checked_signatures_v3::CheckedSignaturesV3,
    errors::PulseError,
    header_v3::BlockHeaderV3,
    monetary_v3::{
        economic_maturity_reached, subsidy_atoms_for_score, total_supply_atoms_for_score,
        MonetaryCadenceSegment, MonetaryV3Error, PRODUCTION_CADENCE_V3,
    },
    native_gd08_order_kernel_v3::{DormantGd08OrderPreview, DormantGd08Role},
    reward_settlement_v3::settlement_outpoint_v3,
    spend_authorization_v3::{ProvenanceUndoV3, SpendApplicationV3, SpendProvenanceV3},
    state_tree_v3::StateTreeV3,
    tx_v3::ChainBindingV3,
    types::{OutPoint, StateRoot, Transaction, Utxo},
    undo_map_v3::{UndoMap, UndoRows},
};

type BlockId = String;

const BODY_BUDGET: DormantNativeHybridBodyBudgetV3 =
    DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS;

fn reject(reason: impl Into<String>) -> PulseError {
    PulseError::InvalidBlock(format!("GD-08 ledger: {}", reason.into()))
}

fn schedule(error: MonetaryV3Error) -> PulseError {
    reject(error.to_string())
}

fn add(a: u64, b: u64) -> Result<u64, PulseError> {
    a.checked_add(b).ok_or_else(|| reject("amount overflow"))
}

fn sub(a: u64, b: u64) -> Result<u64, PulseError> {
    a.checked_sub(b).ok_or_else(|| reject("amount underflow"))
}

/// The next block of the canonical order. `role` and `in_past` must come from
/// authenticated headers; `in_past` answers for strict ancestors only.
#[derive(Clone, Copy)]
pub struct Gd08PlacedBlockV3<'p> {
    pub envelope: &'p BlockEnvelopeV3,
    pub role: DormantGd08Role,
    pub in_past: &'p dyn Fn(&str) -> bool,
}

/// Cumulative totals. `balance + reserved == issued` holds at every position.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gd08TotalsV3 {
    /// Economic ordinal: number of eligible non-genesis positions.
    pub score: u64,
    pub issued: u64,
    /// Subsidy and fees of eligible claims that are not mature yet.
    pub reserved: u64,
    /// Sum of all spendable outputs.
    pub balance: u64,
    /// Fees accepted so far. They are transfers and already inside `reserved` or
    /// `balance`.
    pub fees: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gd08SkipV3 {
    /// The spend is valid but sits in a red block.
    RedPolicy,
    /// An input was already consumed, is not mature, or its parent did not settle; or
    /// the spend needs a reward that is worth something else, or nothing, in this order.
    UnavailableInput,
}

/// What one position of the order did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gd08PositionV3 {
    pub block: BlockId,
    pub role: DormantGd08Role,
    /// Economic ordinal; `None` for a red block.
    pub score: Option<u64>,
    pub subsidy: u64,
    pub fees: u64,
    pub accepted: Vec<String>,
    pub skipped: Vec<(String, Gd08SkipV3)>,
    /// Rewards that became spendable at the end of this position.
    pub released: Vec<OutPoint>,
}

/// Complete monetary state after a prefix of the canonical order.
#[derive(Debug, Clone)]
pub struct Gd08LedgerV3<'a> {
    binding: &'a ChainBindingV3,
    cadence: &'a [MonetaryCadenceSegment],
    provenance: SpendProvenanceV3<'a>,
    live: UndoMap<OutPoint, Utxo>,
    /// Commits to `live`.
    tree: StateTreeV3,
    /// Immature rewards by their economic ordinal, oldest first.
    pending: UndoMap<u64, Utxo>,
    placed: UndoMap<BlockId, ()>,
    totals: Gd08TotalsV3,
}

/// What one position changed in a ledger.
#[derive(Debug)]
pub(crate) struct Gd08UndoV3 {
    provenance: ProvenanceUndoV3,
    live: UndoRows<OutPoint, Utxo>,
    pending: UndoRows<u64, Utxo>,
    placed: UndoRows<BlockId, ()>,
    totals: Gd08TotalsV3,
}

#[cfg(any(test, feature = "pulsehash-study"))]
/// A complete ledger as plain rows, sorted by key. The state root of its block commits
/// to `live` only.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Gd08LedgerRowsV3 {
    live: Vec<Utxo>,
    pending: Vec<(u64, Utxo)>,
    placed: Vec<BlockId>,
    totals: Gd08TotalsV3,
    /// Digest of the provenance. Its rows are given out apart.
    provenance: String,
}

impl<'a> Gd08LedgerV3<'a> {
    /// Start from the pinned zero-issuance genesis on the production cadence.
    pub fn from_genesis(
        binding: &'a ChainBindingV3,
        genesis: &BlockEnvelopeV3,
    ) -> Result<Self, PulseError> {
        Self::from_genesis_with_cadence(binding, genesis, &PRODUCTION_CADENCE_V3)
    }

    pub(crate) fn from_genesis_with_cadence(
        binding: &'a ChainBindingV3,
        genesis: &BlockEnvelopeV3,
        cadence: &'a [MonetaryCadenceSegment],
    ) -> Result<Self, PulseError> {
        if genesis.header.height != 0 {
            return Err(reject("the first block must be genesis"));
        }
        let mut provenance = SpendProvenanceV3::new(binding, BTreeMap::new())?;
        // Pins the genesis hash and its empty body.
        let _ = provenance.authorize_body(genesis, &|_| false, BODY_BUDGET)?;
        Ok(Self {
            binding,
            cadence,
            provenance,
            live: UndoMap::new(BTreeMap::new()),
            tree: StateTreeV3::default(),
            pending: UndoMap::new(BTreeMap::new()),
            placed: UndoMap::new(BTreeMap::from([(genesis.hash.clone(), ())])),
            totals: Gd08TotalsV3::default(),
        })
    }

    #[cfg(any(test, feature = "pulsehash-study"))]
    pub(crate) fn cadence(&self) -> &'a [MonetaryCadenceSegment] {
        self.cadence
    }

    #[cfg(any(test, feature = "pulsehash-study"))]
    /// Every row. `needed` names the placed blocks that a later one may have as parent.
    pub(crate) fn rows(&self, needed: impl Fn(&str) -> bool) -> Gd08LedgerRowsV3 {
        Gd08LedgerRowsV3 {
            live: self.live.values().cloned().collect(),
            pending: (*self.pending).clone().into_iter().collect(),
            placed: self
                .placed
                .keys()
                .filter(|id| needed(id))
                .cloned()
                .collect(),
            totals: self.totals,
            provenance: self.provenance.digest(),
        }
    }

    #[cfg(any(test, feature = "pulsehash-study"))]
    /// The provenance rows that no store has yet.
    pub(crate) fn provenance_rows(&self) -> StoredRowsV3 {
        self.provenance.rows()
    }

    #[cfg(any(test, feature = "pulsehash-study"))]
    /// Read the present rows of the provenance from `store` from now on, which must have
    /// all of them.
    pub(crate) fn store_provenance(
        &mut self,
        store: Arc<dyn ProvenanceStoreV3>,
    ) -> Result<(), PulseError> {
        let digest = self.provenance.digest();
        let checked = Arc::clone(self.provenance.checked());
        self.provenance = SpendProvenanceV3::from_store(self.binding, store, &digest, checked)?;
        Ok(())
    }

    #[cfg(any(test, feature = "pulsehash-study"))]
    /// Continue from authenticated rows. This checks that they agree with each other and
    /// with `tip`, the header of the block they were taken at.
    pub(crate) fn from_rows(
        binding: &'a ChainBindingV3,
        cadence: &'a [MonetaryCadenceSegment],
        rows: Gd08LedgerRowsV3,
        tip: &BlockHeaderV3,
        store: Arc<dyn ProvenanceStoreV3>,
    ) -> Result<Self, PulseError> {
        let reserved = rows
            .pending
            .iter()
            .try_fold(0, |sum, (_, coin)| add(sum, coin.amount))?;
        if reserved != rows.totals.reserved {
            return Err(reject("reserve differs from the pending rewards"));
        }
        let ledger = Self {
            binding,
            cadence,
            provenance: SpendProvenanceV3::from_store(
                binding,
                store,
                &rows.provenance,
                Arc::default(),
            )?,
            tree: rows.live.iter().collect(),
            live: UndoMap::new(
                rows.live
                    .into_iter()
                    .map(|coin| (coin.outpoint.clone(), coin))
                    .collect(),
            ),
            pending: UndoMap::new(rows.pending.into_iter().collect()),
            placed: UndoMap::new(rows.placed.into_iter().map(|id| (id, ())).collect()),
            totals: rows.totals,
        };
        ledger.check_conservation()?;
        ledger.audit()?;
        ledger.require_state_root(tip)?;
        Ok(ledger)
    }

    /// Spends whose signatures this node verified before.
    #[cfg(any(test, feature = "pulsehash-study"))]
    pub(crate) fn checked(&self) -> &Arc<CheckedSignaturesV3> {
        self.provenance.checked()
    }

    pub fn totals(&self) -> Gd08TotalsV3 {
        self.totals
    }

    pub fn live(&self) -> &BTreeMap<OutPoint, Utxo> {
        &self.live
    }

    /// The body of a block whose whole past is this order: `claim` and then every
    /// candidate that would settle in it and still fits, in the given order.
    ///
    /// Signatures and stable identities are not checked here: a candidate must have
    /// been authorized before, against any state. Everything that can change with the
    /// state is checked, so a stale candidate is left out instead of spoiling the block.
    /// Live inputs also mean that no block of this order settled the candidate before.
    pub fn compose_body(
        &self,
        claim: Transaction,
        candidates: &[Transaction],
    ) -> Result<Vec<Transaction>, PulseError> {
        let mut meter = HybridBodyMeterV3::default().charge(&claim, &BODY_BUDGET)?;
        let mut body = vec![claim];
        let mut spent = BTreeSet::new();
        for tx in candidates {
            let Ok(next) = meter.charge(tx, &BODY_BUDGET) else {
                continue;
            };
            let inputs: BTreeSet<_> = tx.inputs.iter().map(|i| &i.previous_output).collect();
            if inputs.len() != tx.inputs.len() || !spent.is_disjoint(&inputs) || !self.conserves(tx)
            {
                continue;
            }
            spent.extend(inputs);
            meter = next;
            body.push(tx.clone());
        }
        Ok(body)
    }

    /// Whether every input is live and together they pay the outputs and the fee.
    fn conserves(&self, tx: &Transaction) -> bool {
        let paid = tx.inputs.iter().try_fold(0_u64, |sum, input| {
            sum.checked_add(self.live.get(&input.previous_output)?.amount)
        });
        let owed = tx
            .outputs
            .iter()
            .try_fold(tx.fee, |sum, output| sum.checked_add(output.amount));
        paid.is_some() && paid == owed
    }

    /// Apply the next block of the order. The ledger is consumed, so an error can never
    /// leave a partly applied state behind: keep a clone to try another block.
    pub fn apply(
        mut self,
        next: Gd08PlacedBlockV3<'_>,
    ) -> Result<(Self, Gd08PositionV3), PulseError> {
        let (position, _) = self.place(next)?;
        Ok((self, position))
    }

    /// Apply the next block of the order in place. On error the ledger is unchanged.
    pub(crate) fn place(
        &mut self,
        next: Gd08PlacedBlockV3<'_>,
    ) -> Result<(Gd08PositionV3, Gd08UndoV3), PulseError> {
        let totals = self.totals;
        let placed = self.advance(next);
        let undo = Gd08UndoV3 {
            provenance: self.provenance.take_undo(),
            live: self.live.take(),
            pending: self.pending.take(),
            placed: self.placed.take(),
            totals,
        };
        match placed {
            Ok(position) => {
                self.follow(&undo.live);
                Ok((position, undo))
            }
            Err(error) => {
                let _ = self.swap(undo);
                Err(error)
            }
        }
    }

    /// Undo the newest position. The result does it again in the same way.
    pub(crate) fn swap(&mut self, undo: Gd08UndoV3) -> Gd08UndoV3 {
        let live = self.live.swap(undo.live);
        self.follow(&live);
        Gd08UndoV3 {
            provenance: self.provenance.swap(undo.provenance),
            live,
            pending: self.pending.swap(undo.pending),
            placed: self.placed.swap(undo.placed),
            totals: std::mem::replace(&mut self.totals, undo.totals),
        }
    }

    /// Bring the tree up to date with the outputs named in `changed`.
    fn follow(&mut self, changed: &UndoRows<OutPoint, Utxo>) {
        for (outpoint, _) in changed {
            match self.live.get(outpoint) {
                Some(coin) => self.tree.insert(coin),
                None => {
                    self.tree.remove(outpoint);
                }
            }
        }
    }

    fn advance(&mut self, next: Gd08PlacedBlockV3<'_>) -> Result<Gd08PositionV3, PulseError> {
        let envelope = next.envelope;
        let hash = &envelope.hash;
        if envelope.header.height == 0 || self.placed.contains_key(hash) {
            return Err(reject("block is already placed"));
        }
        if !envelope
            .header
            .parents
            .iter()
            .all(|parent| self.placed.contains_key(parent))
        {
            return Err(reject("order is not parent-ready"));
        }

        // Rule 2: the complete body, red and losing spends included, before accounting.
        // This order is a spine block's own view, but not a merged block's.
        let body = if next.role == DormantGd08Role::Selected {
            self.provenance
                .authorize_body(envelope, next.in_past, BODY_BUDGET)?
        } else {
            self.provenance
                .authorize_merged_body(envelope, next.in_past, BODY_BUDGET)?
        };
        let claim = body.claim().ok_or_else(|| reject("missing reward claim"))?;
        let eligible = next.role != DormantGd08Role::MergeRed;
        let mut position = Gd08PositionV3 {
            block: hash.clone(),
            role: next.role,
            score: None,
            subsidy: 0,
            fees: 0,
            accepted: Vec::new(),
            skipped: Vec::new(),
            released: Vec::new(),
        };

        // Rule 3: first eligible live spend wins.
        for spend in body.spends() {
            let txid = spend.transaction().txid.clone();
            if !eligible {
                self.provenance.record_skipped(&txid)?;
                position.skipped.push((txid, Gd08SkipV3::RedPolicy));
                continue;
            }
            let tx = spend.transaction();
            let inputs = tx.inputs.iter().map(|input| input.previous_output.clone());
            let outputs = (0..).zip(&tx.outputs).map(|(index, _)| OutPoint {
                txid: txid.clone(),
                index,
            });
            let live = self.live.changing(inputs.chain(outputs));
            match spend.apply(live, envelope.header.height)? {
                SpendApplicationV3::UnavailableInput => {
                    self.provenance.record_skipped(&txid)?;
                    position.skipped.push((txid, Gd08SkipV3::UnavailableInput));
                }
                SpendApplicationV3::Applied { fee } => {
                    position.fees = add(position.fees, fee)?;
                    self.provenance.record_settled(&txid)?;
                    position.accepted.push(txid);
                }
            }
        }

        let mut coin = Utxo {
            outpoint: settlement_outpoint_v3(self.binding.chain_id(), hash, &claim.txid),
            address: claim.outputs[0].address.clone(),
            amount: 0,
            coinbase: true,
            height: envelope.header.height,
        };
        if eligible {
            let score = add(self.totals.score, 1)?;
            position.score = Some(score);
            position.subsidy = subsidy_atoms_for_score(score, self.cadence).map_err(schedule)?;
            self.totals.score = score;
            self.totals.issued = add(self.totals.issued, position.subsidy)?;
            self.totals.fees = add(self.totals.fees, position.fees)?;
            self.totals.balance = sub(self.totals.balance, position.fees)?;

            // Rule 4: reserve subsidy and fees for this claim.
            let reward = add(position.subsidy, position.fees)?;
            self.totals.reserved = add(self.totals.reserved, reward)?;
            coin.amount = reward;
            if reward > 0 {
                self.pending.insert(score, coin.clone());
            }
            self.release_mature(score, &mut position.released)?;
        }
        self.provenance.record_reward(&coin, hash)?;
        self.check_conservation()?;
        self.placed.insert(hash.clone(), ());
        Ok(position)
    }

    /// Rule 5: after this position's spends, release every reward that is now mature.
    fn release_mature(
        &mut self,
        score: u64,
        released: &mut Vec<OutPoint>,
    ) -> Result<(), PulseError> {
        while let Some((&origin, coin)) = self.pending.first_key_value() {
            if !economic_maturity_reached(origin, score, self.cadence).map_err(schedule)? {
                break;
            }
            let coin = coin.clone();
            self.pending.remove(&origin);
            self.totals.reserved = sub(self.totals.reserved, coin.amount)?;
            self.totals.balance = add(self.totals.balance, coin.amount)?;
            released.push(coin.outpoint.clone());
            if self.live.insert(coin.outpoint.clone(), coin) {
                return Err(reject("reward identity reused"));
            }
        }
        Ok(())
    }

    fn check_conservation(&self) -> Result<(), PulseError> {
        let supply =
            total_supply_atoms_for_score(self.totals.score, self.cadence).map_err(schedule)?;
        if self.totals.issued != supply || add(self.totals.balance, self.totals.reserved)? != supply
        {
            return Err(reject("conservation failure"));
        }
        Ok(())
    }

    /// Canonical root of the spendable outputs.
    pub fn state_root(&self) -> StateRoot {
        self.tree.state_root()
    }

    /// Recount the balance and rebuild the root from every spendable output. This reads
    /// all of them, so it is for complete replays and not for each block.
    pub fn audit(&self) -> Result<(), PulseError> {
        let counted = self
            .live
            .values()
            .try_fold(0, |sum, coin| add(sum, coin.amount))?;
        if counted != self.totals.balance {
            return Err(reject("balance differs from the live set"));
        }
        if self.live.iter().any(|(key, coin)| *key != coin.outpoint) {
            return Err(reject("live output under another outpoint"));
        }
        if self.live.values().collect::<StateTreeV3>().root() != self.tree.root() {
            return Err(reject("state tree differs from the live set"));
        }
        Ok(())
    }

    /// Check a block evaluated as the tip of its own order. Merged blocks committed to
    /// their own view, so their roots must not be compared with this ledger.
    pub fn require_state_root(&self, tip: &BlockHeaderV3) -> Result<(), PulseError> {
        if self.state_root() != tip.state_root {
            return Err(reject("state root mismatch"));
        }
        Ok(())
    }
}

/// Whether `target` is a strict ancestor of `id`. Derived heights only decrease along
/// parents, so nothing at or below the target's height needs a visit.
fn is_strict_ancestor(
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    id: &str,
    target: &str,
) -> bool {
    let Some(floor) = envelopes.get(target).map(|body| body.header.height) else {
        return false;
    };
    let (mut stack, mut seen) = (vec![id], BTreeSet::new());
    while let Some(body) = stack.pop().and_then(|id| envelopes.get(id)) {
        for parent in &body.header.parents {
            if parent == target {
                return true;
            }
            let above = envelopes
                .get(parent)
                .is_some_and(|body| body.header.height > floor);
            if above && seen.insert(parent.as_str()) {
                stack.push(parent);
            }
        }
    }
    false
}

/// Recompute the ledger of one complete, authenticated order from genesis and check
/// its tip's root. This is the reference for every incremental or restored ledger.
pub fn replay_gd08_ledger_v3<'a>(
    binding: &'a ChainBindingV3,
    order: &DormantGd08OrderPreview,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
) -> Result<(Gd08LedgerV3<'a>, Vec<Gd08PositionV3>), PulseError> {
    replay_with_cadence(binding, order, envelopes, &PRODUCTION_CADENCE_V3)
}

pub(crate) fn replay_with_cadence<'a>(
    binding: &'a ChainBindingV3,
    order: &DormantGd08OrderPreview,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    cadence: &'a [MonetaryCadenceSegment],
) -> Result<(Gd08LedgerV3<'a>, Vec<Gd08PositionV3>), PulseError> {
    if order.ordered.len() != envelopes.len()
        || !order.ordered.iter().all(|id| {
            order.slots.contains_key(id) && envelopes.get(id).is_some_and(|body| &body.hash == id)
        })
    {
        return Err(reject("order and bodies differ"));
    }
    let (first, rest) = order
        .ordered
        .split_first()
        .ok_or_else(|| reject("empty order"))?;
    let tip = order
        .selected_spine
        .last()
        .filter(|tip| Some(*tip) == order.ordered.last())
        .ok_or_else(|| reject("order does not end at its selected tip"))?;
    let mut ledger = Gd08LedgerV3::from_genesis_with_cadence(binding, &envelopes[first], cadence)?;
    let mut positions = Vec::with_capacity(rest.len());
    for id in rest {
        let (next, position) = ledger.apply(Gd08PlacedBlockV3 {
            envelope: &envelopes[id],
            role: order.slots[id].role,
            in_past: &|hash| is_strict_ancestor(envelopes, id, hash),
        })?;
        ledger = next;
        positions.push(position);
    }
    ledger.audit()?;
    ledger.require_state_root(&envelopes[tip].header)?;
    Ok((ledger, positions))
}

#[cfg(test)]
#[path = "gd08_ledger_v3/tests.rs"]
pub(crate) mod tests;

//! Single hybrid spend-authorization authority for native v3 (PQ-04 D6/D8/D9, #1601).
//!
//! Every native v3 path that moves value must obtain an [`AuthorizedSpendV3`] here
//! before it does any accounting: mempool admission, block bodies and GD-08 replay.
//! The proof types have private fields and no public constructor, so holding one means
//! that ownership, exact conservation, the stable txid and **both** the Ed25519 and
//! the ML-DSA-65 signatures over the chain- and genesis-bound D9 message were checked
//! against the exact input records it carries. There is no classical entry point, no
//! algorithm selector and no fallback.
//!
//! What a proof does **not** establish, and the caller still owes:
//!
//! - that the supplied view is authenticated, mature and final;
//! - header hash ancestry, proof of work, GD-08 order and blue/red eligibility;
//! - block ancestry: [`SpendPositionV3::in_past`] is trusted as given;
//! - reward settlement, state roots, persistence and serialization of the writer.
//!
//! Only `BlockEnvelopeV3` bodies can use it. The Merkle root of a `types::Block` commits
//! to txids, and a v3 txid deliberately excludes signatures, so that body format cannot
//! commit to hybrid witnesses. The adapter built on it was retired and deleted.
//!
//! No runtime, RPC, P2P or startup path calls this module yet.

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    block_envelope_v3::{
        validate_dormant_native_hybrid_witness_envelope_v3, BlockEnvelopeV3,
        DormantNativeHybridBodyBudgetV3,
    },
    errors::PulseError,
    reward_settlement_v3::validate_dormant_hybrid_non_genesis_reward_v3,
    tx_v3::{validate_dormant_hybrid_utxo_spend_v3, ChainBindingV3},
    types::{OutPoint, Transaction, Utxo},
    undo_map_v3::{UndoMap, UndoRows},
};

fn reject(reason: impl Into<String>) -> PulseError {
    PulseError::InvalidTransaction(format!("native v3 spend authorization: {}", reason.into()))
}

/// `Utxo` has no equality: compare every field of two records.
pub(crate) fn same_record(a: &Utxo, b: &Utxo) -> bool {
    a.outpoint == b.outpoint
        && a.address == b.address
        && a.amount == b.amount
        && a.coinbase == b.coinbase
        && a.height == b.height
}

/// Whether a live record is the one a proof was made for. An ordinary output's txid
/// commits to its address and amount, but its height depends on which occurrence of a
/// repeated transaction was accepted, so only a reward's height is compared.
fn same_authorized_record(live: &Utxo, authorized: &Utxo) -> bool {
    live.outpoint == authorized.outpoint
        && live.address == authorized.address
        && live.amount == authorized.amount
        && live.coinbase == authorized.coinbase
        && (!live.coinbase || live.height == authorized.height)
}

/// Proof that one spend is authorized against the exact input records it carries.
/// It borrows the transaction, so the verified bytes cannot change under the proof.
#[derive(Debug)]
#[must_use]
pub struct AuthorizedSpendV3<'a> {
    tx: &'a Transaction,
    binding: &'a ChainBindingV3,
    inputs: Vec<Utxo>,
    /// The reward amounts this spend needs do not exist in the replayed order.
    other_view: bool,
}

/// Outcome of applying an authorized spend to a live set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum SpendApplicationV3 {
    Applied {
        fee: u64,
    },
    /// An input was consumed earlier in this order or never became live. The live set
    /// is unchanged. This is a conflict loser, not an invalid spend.
    UnavailableInput,
}

/// Verify one spend against `view`. This is the only constructor of a spend proof.
///
/// `view` may hold more rows than the spend needs; only its inputs are read. Resource
/// budgets must be charged before calling: a failure can cost full verification.
pub fn authorize_spend_v3<'a>(
    tx: &'a Transaction,
    binding: &'a ChainBindingV3,
    view: &BTreeMap<OutPoint, Utxo>,
) -> Result<AuthorizedSpendV3<'a>, PulseError> {
    validate_dormant_hybrid_utxo_spend_v3(tx, binding, view)?;
    let inputs = tx
        .inputs
        .iter()
        .map(|input| {
            view.get(&input.previous_output)
                .cloned()
                .ok_or_else(|| reject("authorized input vanished"))
        })
        .collect::<Result<_, _>>()?;
    Ok(AuthorizedSpendV3 {
        tx,
        binding,
        inputs,
        other_view: false,
    })
}

impl<'a> AuthorizedSpendV3<'a> {
    pub fn transaction(&self) -> &'a Transaction {
        self.tx
    }

    /// Chain and genesis the signatures were verified for.
    pub fn binding(&self) -> &'a ChainBindingV3 {
        self.binding
    }

    /// Input records the spend was authorized against, in input order. For a merged
    /// spend that needs other reward amounts, those amounts are only implied by
    /// conservation and [`Self::apply`] never settles it.
    pub fn inputs(&self) -> &[Utxo] {
        &self.inputs
    }

    pub fn into_inputs(self) -> Vec<Utxo> {
        self.inputs
    }

    /// Records this spend creates when accepted at `height`.
    fn created(&self, height: u64) -> Result<Vec<Utxo>, PulseError> {
        self.tx
            .outputs
            .iter()
            .enumerate()
            .map(|(index, output)| {
                Ok(Utxo {
                    outpoint: OutPoint {
                        txid: self.tx.txid.clone(),
                        index: u32::try_from(index).map_err(|_| reject("output index overflow"))?,
                    },
                    address: output.address.clone(),
                    amount: output.amount,
                    coinbase: false,
                    height,
                })
            })
            .collect()
    }

    /// Consume the inputs and create the outputs in `live`, or change nothing.
    ///
    /// An unavailable input is an ordinary conflict. A live record that differs from
    /// the authorized one, or an output identity that already exists, is an error: the
    /// proof does not belong to this state.
    pub fn apply(
        &self,
        live: &mut BTreeMap<OutPoint, Utxo>,
        height: u64,
    ) -> Result<SpendApplicationV3, PulseError> {
        if self.other_view {
            return Ok(SpendApplicationV3::UnavailableInput);
        }
        let mut unavailable = false;
        for record in &self.inputs {
            match live.get(&record.outpoint) {
                Some(current) if same_authorized_record(current, record) => {}
                Some(_) => return Err(reject("live input differs from the authorized record")),
                None => unavailable = true,
            }
        }
        if unavailable {
            return Ok(SpendApplicationV3::UnavailableInput);
        }
        let created = self.created(height)?;
        if created.iter().any(|coin| live.contains_key(&coin.outpoint)) {
            return Err(reject("output identity reused"));
        }
        // Nothing below can fail.
        for record in &self.inputs {
            live.remove(&record.outpoint);
        }
        for coin in created {
            live.insert(coin.outpoint.clone(), coin);
        }
        Ok(SpendApplicationV3::Applied { fee: self.tx.fee })
    }
}

/// Proof for one complete native body: witness commitment, leading reward claim and
/// every spend, in body order. It is not block admission.
#[derive(Debug)]
#[must_use]
pub struct AuthorizedBodyV3<'a> {
    envelope: &'a BlockEnvelopeV3,
    claim: Option<&'a Transaction>,
    spends: Vec<AuthorizedSpendV3<'a>>,
}

impl<'a> AuthorizedBodyV3<'a> {
    pub fn envelope(&self) -> &'a BlockEnvelopeV3 {
        self.envelope
    }

    /// The validated amountless reward claim; `None` only for genesis.
    pub fn claim(&self) -> Option<&'a Transaction> {
        self.claim
    }

    pub fn spends(&self) -> &[AuthorizedSpendV3<'a>] {
        &self.spends
    }
}

/// Where a spend appears. `in_past` answers whether a block is a strict ancestor of
/// `block`; the caller must derive it from authenticated headers.
#[derive(Clone, Copy)]
pub struct SpendPositionV3<'p> {
    pub block: &'p str,
    pub height: u64,
    pub in_past: &'p dyn Fn(&str) -> bool,
}

/// Input records known at a point of one canonical order: the opening view plus the
/// outputs of every spend authorized so far, **including later conflict losers**.
///
/// It exists so that a losing spend and its descendants are still authorized instead
/// of being waved through as conflicts. It is never a spendable set: accounting uses
/// [`AuthorizedSpendV3::apply`] on a separate live set.
///
/// A spend is judged only against the opening view, its own block's past and earlier
/// spends of its own body. Its validity is therefore a property of the block and does
/// not depend on which tip, and hence which order, is being replayed:
///
/// - an input created in a parallel block is unknown provenance in every order;
/// - a stable txid may repeat across parallel blocks, with the same or another valid
///   witness. Every occurrence is verified, and accounting lets the first eligible
///   one win. Repeating a txid of the block's own past, body or opening is an error.
///
/// Reward amounts are the exception: they depend on the order. A block on the selected
/// spine is replayed in its own view, so its reward inputs must match exactly. A merged
/// block was accepted in another view, where a claim may have been paid differently or
/// here not at all. [`Self::authorize_merged_body`] therefore checks everything except
/// those amounts, and a spend that needs other amounts can never settle in this order.
#[derive(Debug, Clone)]
pub struct SpendProvenanceV3<'a> {
    binding: &'a ChainBindingV3,
    records: UndoMap<OutPoint, Utxo>,
    /// Claims that earn nothing in this order. Amount zero: identity and owner only.
    unpaid_claims: UndoMap<OutPoint, Utxo>,
    opening_txids: BTreeSet<String>,
    /// Blocks carrying each spend seen so far.
    occurrences: UndoMap<String, Vec<String>>,
    /// Spends that this order carries but has not settled. A descendant may carry them
    /// again; every other identity of its past is used up.
    unsettled: UndoMap<String, ()>,
}

#[cfg(any(test, feature = "pulsehash-study"))]
/// A complete provenance as plain rows, sorted by key.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProvenanceRowsV3 {
    records: Vec<Utxo>,
    unpaid_claims: Vec<Utxo>,
    opening_txids: Vec<String>,
    occurrences: Vec<(String, Vec<String>)>,
    unsettled: Vec<String>,
}

/// What a part of an order changed in a provenance.
#[derive(Debug)]
pub(crate) struct ProvenanceUndoV3 {
    records: UndoRows<OutPoint, Utxo>,
    unpaid_claims: UndoRows<OutPoint, Utxo>,
    occurrences: UndoRows<String, Vec<String>>,
    unsettled: UndoRows<String, ()>,
}

impl<'a> SpendProvenanceV3<'a> {
    /// `opening` must already be authenticated by the caller.
    pub fn new(
        binding: &'a ChainBindingV3,
        opening: BTreeMap<OutPoint, Utxo>,
    ) -> Result<Self, PulseError> {
        let mut opening_txids = BTreeSet::new();
        for (outpoint, record) in &opening {
            if outpoint != &record.outpoint || record.amount == 0 {
                return Err(reject("malformed opening record"));
            }
            opening_txids.insert(outpoint.txid.clone());
        }
        Ok(Self {
            binding,
            records: UndoMap::new(opening),
            unpaid_claims: UndoMap::new(BTreeMap::new()),
            opening_txids,
            occurrences: UndoMap::new(BTreeMap::new()),
            unsettled: UndoMap::new(BTreeMap::new()),
        })
    }

    #[cfg(any(test, feature = "pulsehash-study"))]
    /// Every row, to continue elsewhere with [`Self::from_rows`].
    pub(crate) fn rows(&self) -> ProvenanceRowsV3 {
        ProvenanceRowsV3 {
            records: self.records.values().cloned().collect(),
            unpaid_claims: self.unpaid_claims.values().cloned().collect(),
            opening_txids: self.opening_txids.iter().cloned().collect(),
            occurrences: (*self.occurrences).clone().into_iter().collect(),
            unsettled: self.unsettled.keys().cloned().collect(),
        }
    }

    #[cfg(any(test, feature = "pulsehash-study"))]
    /// `rows` must already be authenticated by the caller.
    pub(crate) fn from_rows(binding: &'a ChainBindingV3, rows: ProvenanceRowsV3) -> Self {
        let by_outpoint = |coins: Vec<Utxo>| {
            let rows = coins.into_iter().map(|coin| (coin.outpoint.clone(), coin));
            UndoMap::new(rows.collect())
        };
        Self {
            binding,
            records: by_outpoint(rows.records),
            unpaid_claims: by_outpoint(rows.unpaid_claims),
            opening_txids: rows.opening_txids.into_iter().collect(),
            occurrences: UndoMap::new(rows.occurrences.into_iter().collect()),
            unsettled: UndoMap::new(rows.unsettled.into_iter().map(|txid| (txid, ())).collect()),
        }
    }

    /// The changes since the last call.
    pub(crate) fn take_undo(&mut self) -> ProvenanceUndoV3 {
        ProvenanceUndoV3 {
            records: self.records.take(),
            unpaid_claims: self.unpaid_claims.take(),
            occurrences: self.occurrences.take(),
            unsettled: self.unsettled.take(),
        }
    }

    /// Undo the newest changes. The result does them again in the same way.
    pub(crate) fn swap(&mut self, undo: ProvenanceUndoV3) -> ProvenanceUndoV3 {
        ProvenanceUndoV3 {
            records: self.records.swap(undo.records),
            unpaid_claims: self.unpaid_claims.swap(undo.unpaid_claims),
            occurrences: self.occurrences.swap(undo.occurrences),
            unsettled: self.unsettled.swap(undo.unsettled),
        }
    }

    /// Whether `txid` is in the opening view, the past of `at`, or earlier in its body.
    fn visible(&self, txid: &str, at: SpendPositionV3<'_>) -> bool {
        self.opening_txids.contains(txid)
            || self.occurrences.get(txid).is_some_and(|blocks| {
                blocks
                    .iter()
                    .any(|block| block == at.block || (at.in_past)(block))
            })
    }

    /// Whether a block at `at` may not carry `txid` because its past already settled it.
    /// A merged block answered that in its own view, where other spends may have settled.
    fn used_up(&self, txid: &str, at: SpendPositionV3<'_>, merged: bool) -> bool {
        let in_body = || {
            self.occurrences
                .get(txid)
                .is_some_and(|blocks| blocks.iter().any(|block| block == at.block))
        };
        self.opening_txids.contains(txid)
            || in_body()
            || !merged && !self.unsettled.contains_key(txid) && self.visible(txid, at)
    }

    /// The accounting of this order settled an authorized spend.
    pub(crate) fn record_settled(&mut self, txid: &str) {
        self.unsettled.remove(&txid.to_owned());
    }

    /// The accounting of this order skipped an authorized spend. Without this call it
    /// counts as settled, which refuses every later repetition.
    pub(crate) fn record_skipped(&mut self, txid: &str) {
        // A skipped repetition says nothing about the occurrences before it.
        if self
            .occurrences
            .get(txid)
            .is_some_and(|blocks| blocks.len() == 1)
        {
            self.unsettled.insert(txid.to_owned(), ());
        }
    }

    /// Authorize the next spend of the order and record its outputs. On error the
    /// provenance is unchanged.
    pub fn authorize_spend<'t>(
        &mut self,
        tx: &'t Transaction,
        at: SpendPositionV3<'_>,
    ) -> Result<AuthorizedSpendV3<'t>, PulseError>
    where
        'a: 't,
    {
        self.authorize_in_view(tx, at, false)
    }

    fn authorize_in_view<'t>(
        &mut self,
        tx: &'t Transaction,
        at: SpendPositionV3<'_>,
        merged: bool,
    ) -> Result<AuthorizedSpendV3<'t>, PulseError>
    where
        'a: 't,
    {
        if self.used_up(&tx.txid, at, merged) {
            return Err(reject("duplicate transaction identity"));
        }
        if tx.inputs.iter().any(|input| {
            let outpoint = &input.previous_output;
            !(self.records.contains_key(outpoint)
                || merged && self.unpaid_claims.contains_key(outpoint))
                || !self.visible(&input.previous_output.txid, at)
        }) {
            return Err(reject("unknown input provenance"));
        }
        // A repeated txid is verified again: its witness may differ.
        let other_view = if merged { self.other_view(tx)? } else { None };
        let mut authorized = authorize_spend_v3(
            tx,
            self.binding,
            other_view.as_ref().unwrap_or(&self.records),
        )?;
        authorized.other_view = other_view.is_some();
        // The txid was recomputed above and commits to every output, so a repeated
        // occurrence can only describe the records that are already here.
        for coin in authorized.created(at.height)? {
            if !self.records.contains_key(&coin.outpoint) {
                self.records.insert(coin.outpoint.clone(), coin);
            }
        }
        let mut blocks = self.occurrences.get(&tx.txid).cloned().unwrap_or_default();
        blocks.push(at.block.to_owned());
        self.occurrences.insert(tx.txid.clone(), blocks);
        Ok(authorized)
    }

    /// Input records under which a merged spend conserves value, or `None` when this
    /// order's records do, or when no reward is involved and they must. Only reward
    /// amounts are replaced; the signed message does not cover them.
    fn other_view(&self, tx: &Transaction) -> Result<Option<BTreeMap<OutPoint, Utxo>>, PulseError> {
        let overflow = || reject("amount overflow");
        let mut needed = tx.fee;
        for output in &tx.outputs {
            needed = needed.checked_add(output.amount).ok_or_else(overflow)?;
        }
        let (mut view, mut rewards) = (BTreeMap::new(), Vec::new());
        let (mut here, mut ordinary) = (Some(0_u64), 0_u64);
        for input in &tx.inputs {
            let outpoint = &input.previous_output;
            let paid = self.records.get(outpoint);
            let coin = paid
                .or_else(|| self.unpaid_claims.get(outpoint))
                .ok_or_else(|| reject("unknown input provenance"))?;
            here = here
                .filter(|_| paid.is_some())
                .and_then(|sum| sum.checked_add(coin.amount));
            if coin.coinbase {
                rewards.push(outpoint);
            } else {
                ordinary = ordinary.checked_add(coin.amount).ok_or_else(overflow)?;
            }
            view.insert(outpoint.clone(), coin.clone());
        }
        if rewards.is_empty() || here == Some(needed) {
            return Ok(None);
        }
        // Every reward was worth at least one atom where this spend was accepted.
        let mut rest = needed
            .checked_sub(ordinary)
            .filter(|rest| *rest >= rewards.len() as u64)
            .ok_or_else(|| reject("input/output/fee mismatch"))?;
        for (left, outpoint) in rewards.into_iter().enumerate().rev() {
            let amount = if left == 0 { rest } else { 1 };
            rest -= amount;
            if let Some(coin) = view.get_mut(outpoint) {
                coin.amount = amount;
            }
        }
        Ok(Some(view))
    }

    /// Authorize a complete body. Structure, budgets and the witness commitment are
    /// checked before any signature. On error the provenance is unchanged.
    pub fn authorize_body<'t>(
        &mut self,
        envelope: &'t BlockEnvelopeV3,
        in_past: &dyn Fn(&str) -> bool,
        budget: DormantNativeHybridBodyBudgetV3,
    ) -> Result<AuthorizedBodyV3<'t>, PulseError>
    where
        'a: 't,
    {
        self.authorize_body_in_view(envelope, in_past, budget, false)
    }

    /// Authorize a merged body again, in an order that is not its own view. The caller
    /// must already have accepted the block in its own view with [`Self::authorize_body`]
    /// and its state root: only that establishes the reward amounts it spends.
    pub fn authorize_merged_body<'t>(
        &mut self,
        envelope: &'t BlockEnvelopeV3,
        in_past: &dyn Fn(&str) -> bool,
        budget: DormantNativeHybridBodyBudgetV3,
    ) -> Result<AuthorizedBodyV3<'t>, PulseError>
    where
        'a: 't,
    {
        self.authorize_body_in_view(envelope, in_past, budget, true)
    }

    fn authorize_body_in_view<'t>(
        &mut self,
        envelope: &'t BlockEnvelopeV3,
        in_past: &dyn Fn(&str) -> bool,
        budget: DormantNativeHybridBodyBudgetV3,
        merged: bool,
    ) -> Result<AuthorizedBodyV3<'t>, PulseError>
    where
        'a: 't,
    {
        validate_dormant_native_hybrid_witness_envelope_v3(envelope, self.binding, budget)?;
        if envelope.header.height == 0 {
            // The envelope check pins the genesis hash and its empty body.
            return Ok(AuthorizedBodyV3 {
                envelope,
                claim: None,
                spends: Vec::new(),
            });
        }
        let claim =
            validate_dormant_hybrid_non_genesis_reward_v3(&envelope.transactions, self.binding)
                .map_err(|error| reject(error.to_string()))?;
        let at = SpendPositionV3 {
            block: &envelope.hash,
            height: envelope.header.height,
            in_past,
        };
        let marks = (self.records.mark(), self.occurrences.mark());
        let mut spends: Vec<AuthorizedSpendV3<'t>> = Vec::new();
        for tx in &envelope.transactions[1..] {
            match self.authorize_in_view(tx, at, merged) {
                Ok(spend) => spends.push(spend),
                Err(error) => {
                    self.records.rewind(marks.0);
                    self.occurrences.rewind(marks.1);
                    return Err(error);
                }
            }
        }
        Ok(AuthorizedBodyV3 {
            envelope,
            claim: Some(claim),
            spends,
        })
    }

    /// Make the settlement output of a claim known to later blocks that have `block` in
    /// their past. A zero amount records a claim that earns nothing in this order; only
    /// merged blocks may refer to it. A paid one is known, not spendable: until the reward is released
    /// into the live set, spending it is an unavailable input.
    pub(crate) fn record_reward(&mut self, coin: &Utxo, block: &str) -> Result<(), PulseError> {
        let txid = &coin.outpoint.txid;
        if self.opening_txids.contains(txid) || self.occurrences.contains_key(txid) {
            return Err(reject("reward identity reused"));
        }
        let known = if coin.amount == 0 {
            &mut self.unpaid_claims
        } else {
            &mut self.records
        };
        known.insert(coin.outpoint.clone(), coin.clone());
        self.occurrences
            .insert(txid.clone(), vec![block.to_owned()]);
        Ok(())
    }
}

#[cfg(test)]
#[path = "spend_authorization_v3/tests.rs"]
pub(crate) mod tests;

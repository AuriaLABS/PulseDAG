//! A fail-closed, **non-authoritative** GD-08 ordinary-spend diagnostic over
//! native-v3 envelopes whose spends carry hybrid Ed25519 AND ML-DSA-65
//! authorizations (PQ-04 D6/D8/D9). No classical fallback (#1702).
//!
//! Order and blue/red roles derive from the authenticated GD-08 order kernel
//! over exact native-v3 headers; the header PoW is the current dormant fixture
//! PoW and is PROVISIONAL pending #1628. Every spend, including later conflict
//! losers and policy-excluded red spends, is authorized and value-checked
//! before any accounting, so an invalid envelope is never reported as a
//! conflict.
//!
//! The opening rows are a caller-asserted precondition: they must already be
//! spendable (mature) at the candidate's monetary position. This module does
//! NOT authenticate them, mint or mature rewards, settle reward claims, check
//! committed header state roots, select a monetary policy or authorize block
//! admission, mining, P2P, startup or contracts. The returned root covers the
//! ordinary-spend prefix only and must not be compared with an issuance root.
//!
//! The separate pulsehash-study module replays the selected proof from
//! zero issuance and studies the first two maturities. It has no live callers.

use std::collections::{BTreeMap, BTreeSet};

#[cfg(feature = "pulsehash-study")]
use crate::spend_authorization_v3::authorize_spend_v3;
use crate::{
    block_envelope_v3::{
        validate_dormant_native_hybrid_witness_envelope_v3, BlockEnvelopeV3,
        DormantNativeHybridBodyBudgetV3,
    },
    errors::PulseError,
    header_v3::BlockHeaderV3,
    native_gd08_order_kernel_v3::{
        derive_dormant_native_gd08_order_from_ghostdag_trial, DormantGd08OrderPreview,
        DormantGd08Role,
    },
    native_parent_dag_context_v3::MAX_DORMANT_V3_DAG_HEADERS,
    spend_authorization_v3::{SpendApplicationV3, SpendPositionV3, SpendProvenanceV3},
    state::UtxoState,
    tx_v3::ChainBindingV3,
    types::{BlockId, OutPoint, Transaction, Utxo},
};

// Strictly local diagnostic memory budgets; not network consensus values.
const MAX_TRIAL_OPENING_ROWS: usize = 8_192;
const MAX_TRIAL_ORDINARY_TRANSACTIONS: usize = 2_048;
const MAX_TRIAL_TOTAL_INPUTS: usize = 8_192;
const MAX_TRIAL_TOTAL_OUTPUTS: usize = 8_192;

/// Explicit, UNAPPROVED alternatives. Neither is a selected monetary policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DormantGd08OrdinaryHypothesisV3 {
    /// Every ordered block contributes ordinary spends.
    AllEnvelopes,
    /// Spends in `MergeRed` blocks are excluded; they still must authorize.
    EligibleOnly,
}

/// Why an authorized, value-conserving spend did not change the UTXO set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DormantGd08OrdinarySkipV3 {
    /// Excluded by the `EligibleOnly` hypothesis; not a conflict loser.
    RedPolicy,
    /// An input was consumed earlier in this order or never became live.
    UnavailableInput,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DormantGd08OrderedBlockV3 {
    pub block_hash: BlockId,
    pub role: DormantGd08Role,
    pub height: u64,
}

/// `Utxo` has no equality; compare reports through their exported rows.
#[derive(Debug, Clone)]
pub struct DormantGd08HybridOrdinaryTrialV3 {
    pub hypothesis: DormantGd08OrdinaryHypothesisV3,
    pub order_digest: String,
    /// Authenticated order after frozen genesis, with kernel-derived roles.
    pub ordered: Vec<DormantGd08OrderedBlockV3>,
    pub accepted: Vec<String>,
    pub skipped: Vec<(String, DormantGd08OrdinarySkipV3)>,
    /// One entry per ordered block, including zero-fee and excluded blocks.
    /// Ordinary fees only: NOT an authorized reward or coinbase settlement.
    pub fees_by_block: Vec<(BlockId, u64)>,
    pub total_fee: u64,
    pub opening_balance: u64,
    pub balance: u64,
    /// `UtxoState` root of the ordinary-only prefix.
    pub state_root: String,
    /// Live rows, sorted by outpoint.
    pub final_rows: Vec<Utxo>,
}

fn reject(reason: impl Into<String>) -> PulseError {
    PulseError::InvalidTransaction(format!(
        "UNAPPROVED native GD-08 hybrid ordinary trial: {}",
        reason.into()
    ))
}

/// Evaluate one explicit hypothesis over an authenticated hybrid corpus.
///
/// Fails closed on any malformed or unauthorized envelope or spend, unknown
/// input provenance, transaction repeated within one block's past, or u64
/// overflow. Provenance is judged in each block's own past, so the verdict does
/// not depend on the order. Conflicts, repetitions across parallel blocks and
/// policy exclusions are reported, not errors.
#[allow(clippy::too_many_arguments)]
pub fn inspect_dormant_native_gd08_hybrid_ordinary_trial(
    binding: &ChainBindingV3,
    frozen_genesis_ns: u64,
    tip: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    trial_k: usize,
    budget: DormantNativeHybridBodyBudgetV3,
    opening: &[Utxo],
    hypothesis: DormantGd08OrdinaryHypothesisV3,
) -> Result<DormantGd08HybridOrdinaryTrialV3, PulseError> {
    let headers = checked_headers(binding, envelopes, budget, opening)?;
    let genesis = hex::encode(binding.genesis_hash());
    let order = derive_dormant_native_gd08_order_from_ghostdag_trial(
        binding.chain_id(),
        frozen_genesis_ns,
        &genesis,
        tip,
        &headers,
        trial_k,
    )?;
    account_ordinary(binding, envelopes, opening, hypothesis, order)
}

fn checked_headers(
    binding: &ChainBindingV3,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    budget: DormantNativeHybridBodyBudgetV3,
    opening: &[Utxo],
) -> Result<BTreeMap<BlockId, BlockHeaderV3>, PulseError> {
    if envelopes.is_empty() || envelopes.len() > MAX_DORMANT_V3_DAG_HEADERS {
        return Err(reject("bounded envelope count"));
    }
    if opening.len() > MAX_TRIAL_OPENING_ROWS {
        return Err(reject("opening row budget exceeded"));
    }

    // Budgets first, then the hybrid envelope check, which recomputes every
    // stable identity and the witness commitment from the binding.
    let mut headers: BTreeMap<BlockId, BlockHeaderV3> = BTreeMap::new();
    let (mut total_txs, mut total_inputs, mut total_outputs) = (0usize, 0usize, 0usize);
    for (hash, envelope) in envelopes {
        if hash != &envelope.hash {
            return Err(reject("body map key does not match native header hash"));
        }
        for tx in ordinary(envelope)? {
            total_txs += 1;
            total_inputs = total_inputs.saturating_add(tx.inputs.len());
            total_outputs = total_outputs.saturating_add(tx.outputs.len());
        }
        if total_txs > MAX_TRIAL_ORDINARY_TRANSACTIONS
            || total_inputs > MAX_TRIAL_TOTAL_INPUTS
            || total_outputs > MAX_TRIAL_TOTAL_OUTPUTS
        {
            return Err(reject("trial transaction/input/output budget exceeded"));
        }
        validate_dormant_native_hybrid_witness_envelope_v3(envelope, binding, budget)?;
        headers.insert(hash.clone(), envelope.header.clone());
    }
    Ok(headers)
}

// Both callers derive the order from these checked bodies. No external
// entry point accepts a supplied order, role assignment or proof selector.
fn account_ordinary(
    binding: &ChainBindingV3,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    opening: &[Utxo],
    hypothesis: DormantGd08OrdinaryHypothesisV3,
    order: DormantGd08OrderPreview,
) -> Result<DormantGd08HybridOrdinaryTrialV3, PulseError> {
    let genesis = hex::encode(binding.genesis_hash());
    if order.ordered.len() != envelopes.len() || order.ordered.first() != Some(&genesis) {
        return Err(reject(
            "unrelated bodies, missing frozen genesis or incomplete DAG",
        ));
    }
    let mut ordered = Vec::with_capacity(order.ordered.len() - 1);
    for hash in order.ordered.iter().skip(1) {
        let slot = order
            .slots
            .get(hash)
            .ok_or_else(|| reject("missing authenticated GD-08 role"))?;
        ordered.push(DormantGd08OrderedBlockV3 {
            block_hash: hash.clone(),
            role: slot.role,
            height: envelopes[hash].header.height,
        });
    }

    let mut live: BTreeMap<OutPoint, Utxo> = BTreeMap::new();
    let mut opening_balance = 0_u64;
    for coin in opening {
        if coin.outpoint.txid.is_empty() || coin.address.is_empty() || coin.amount == 0 {
            return Err(reject("malformed opening row"));
        }
        opening_balance = opening_balance
            .checked_add(coin.amount)
            .ok_or_else(|| reject("opening balance overflow"))?;
        if live.insert(coin.outpoint.clone(), coin.clone()).is_some() {
            return Err(reject("duplicate opening outpoint"));
        }
    }

    // Pass 1: authorize EVERY spend against its exact historical provenance
    // (opening rows and outputs of spends in its block's own past, accepted or
    // not) before any accounting. Provenance of a losing output records only
    // its signed address and amount; it is never spendable.
    let pasts = strict_pasts(envelopes, &order.ordered)?;
    let mut provenance = SpendProvenanceV3::new(binding, live.clone())?;
    let mut authorized = Vec::with_capacity(ordered.len());
    for block in &ordered {
        let past = &pasts[&block.block_hash];
        let at = SpendPositionV3 {
            block: &block.block_hash,
            height: block.height,
            in_past: &|hash| past.contains(hash),
        };
        let spends = ordinary(&envelopes[&block.block_hash])?
            .iter()
            .map(|tx| provenance.authorize_spend(tx, at))
            .collect::<Result<Vec<_>, _>>()?;
        authorized.push(spends);
    }

    // Pass 2: first-in-order ordinary accounting under the explicit hypothesis.
    let mut accepted = Vec::new();
    let mut skipped = Vec::new();
    let mut fees_by_block = Vec::with_capacity(ordered.len());
    let mut total_fee = 0_u64;
    for (block, spends) in ordered.iter().zip(&authorized) {
        let excluded = hypothesis == DormantGd08OrdinaryHypothesisV3::EligibleOnly
            && block.role == DormantGd08Role::MergeRed;
        let mut block_fee = 0_u64;
        for spend in spends {
            let txid = &spend.transaction().txid;
            if excluded {
                skipped.push((txid.clone(), DormantGd08OrdinarySkipV3::RedPolicy));
                continue;
            }
            match spend.apply(&mut live, block.height)? {
                SpendApplicationV3::UnavailableInput => {
                    skipped.push((txid.clone(), DormantGd08OrdinarySkipV3::UnavailableInput));
                }
                SpendApplicationV3::Applied { fee } => {
                    block_fee = block_fee
                        .checked_add(fee)
                        .ok_or_else(|| reject("block fee overflow"))?;
                    accepted.push(txid.clone());
                }
            }
        }
        total_fee = total_fee
            .checked_add(block_fee)
            .ok_or_else(|| reject("total fee overflow"))?;
        fees_by_block.push((block.block_hash.clone(), block_fee));
    }

    let balance = live.values().try_fold(0_u64, |sum, coin| {
        sum.checked_add(coin.amount)
            .ok_or_else(|| reject("balance overflow"))
    })?;
    if balance.checked_add(total_fee) != Some(opening_balance) {
        return Err(reject("ordinary-prefix conservation failed"));
    }
    Ok(DormantGd08HybridOrdinaryTrialV3 {
        hypothesis,
        order_digest: order.digest,
        ordered,
        accepted,
        skipped,
        fees_by_block,
        total_fee,
        opening_balance,
        balance,
        state_root: live_root(&live)?,
        final_rows: live.into_values().collect(),
    })
}

/// Strict ancestors of every block. `order` is parent-ready and bounded by
/// `MAX_DORMANT_V3_DAG_HEADERS`.
pub(crate) fn strict_pasts<'e>(
    envelopes: &'e BTreeMap<BlockId, BlockEnvelopeV3>,
    order: &[BlockId],
) -> Result<BTreeMap<BlockId, BTreeSet<&'e str>>, PulseError> {
    let mut pasts: BTreeMap<BlockId, BTreeSet<&'e str>> = BTreeMap::new();
    for hash in order {
        let mut past = BTreeSet::new();
        for parent in &envelopes[hash].header.parents {
            let inherited = pasts
                .get(parent)
                .ok_or_else(|| reject("order is not parent-ready"))?;
            past.extend(inherited.iter().copied());
            past.insert(parent.as_str());
        }
        pasts.insert(hash.clone(), past);
    }
    Ok(pasts)
}

pub(crate) fn live_root(live: &BTreeMap<OutPoint, Utxo>) -> Result<String, PulseError> {
    let mut state = UtxoState::default();
    for (outpoint, coin) in live {
        state
            .address_index
            .entry(coin.address.clone())
            .or_default()
            .push(outpoint.clone());
        state.utxos.insert(outpoint.clone(), coin.clone());
    }
    state.compute_state_root()
}

// Only parent-state outputs can fund an ordinary spend. Releases from the
// current position are added by the caller after this check succeeds.
#[cfg(feature = "pulsehash-study")]
fn stage_linear_spends(
    block: &BlockEnvelopeV3,
    binding: &ChainBindingV3,
    live: &mut BTreeMap<OutPoint, Utxo>,
) -> Result<(), PulseError> {
    validate_dormant_native_hybrid_witness_envelope_v3(
        block,
        binding,
        DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS,
    )?;
    let spends = ordinary(block)?;
    if spends.len() > 1 {
        return Err(reject("first maturity study allows at most one spend"));
    }
    for tx in spends {
        // A linear child spends the live eligible set, never mere provenance.
        let spend = authorize_spend_v3(tx, binding, live)?;
        if spend.apply(live, block.header.height)? == SpendApplicationV3::UnavailableInput {
            return Err(reject("first maturity spend input is not live"));
        }
    }
    Ok(())
}

/// Ordinary spends of a body. A non-genesis body must lead with its reward
/// claim, which this diagnostic excludes.
fn ordinary(envelope: &BlockEnvelopeV3) -> Result<&[Transaction], PulseError> {
    if envelope.header.height == 0 {
        return Ok(&envelope.transactions);
    }
    match envelope.transactions.split_first() {
        Some((claim, spends)) if claim.inputs.is_empty() => Ok(spends),
        _ => Err(reject("non-genesis body lacks a leading reward claim")),
    }
}

#[cfg(feature = "pulsehash-study")]
pub mod pulsehash;

#[cfg(all(test, feature = "pulsehash-study"))]
pub(crate) use tests::replay_pulsehash_d8;

#[cfg(test)]
#[path = "native_gd08_hybrid_ordinary_trial_v3/tests.rs"]
mod tests;

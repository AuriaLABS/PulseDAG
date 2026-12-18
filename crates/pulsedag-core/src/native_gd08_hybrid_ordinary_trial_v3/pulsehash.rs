//! Offline matrix/Q64/D=8 replay. The pinned K=32 integration identity
//! enforces eligible-only settlement on a bounded DAG. Historical K=3
//! comparisons retain both hypotheses. Only a fixed prefix can continue
//! through the first two maturities. No live storage or startup authority.

use super::*;
use crate::{
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    monetary_v3::{
        economic_maturity_reached, economic_time_ns_for_score, subsidy_atoms_for_score,
        total_supply_atoms_for_score, COINBASE_MATURITY_NS, PRODUCTION_CADENCE_V3,
    },
    native_gd08_order_kernel_v3::order_replayed_study,
    native_ghostdag_policy_candidate_v3::derive_pulsehash_d8_ghostdag_study,
    pow_v3::{pulsehash_cpu_study::CpuProfile, K32_SETTLEMENT_CHAIN},
    reward_settlement_v3::{settlement_outpoint_v3, validate_dormant_hybrid_non_genesis_reward_v3},
};

pub mod maturity;

#[cfg(test)]
mod settlement_tests;

/// Construct a bounded study from complete bodies only. The prefix is
/// assumed fixed for this experiment. No finality is inferred from PoW.
pub fn start_first_maturity_study<'a>(
    binding: &'a ChainBindingV3,
    genesis_ns: u64,
    tip: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    hypothesis: DormantGd08OrdinaryHypothesisV3,
) -> Result<maturity::FirstMaturity<'a>, PulseError> {
    let prefix =
        inspect_pulsehash_d8_from_genesis(binding, genesis_ns, tip, envelopes, hypothesis)?;
    maturity::FirstMaturity::from_prefix(binding, envelopes, tip, prefix)
}

fn reward_claim<'a>(
    block: &'a BlockEnvelopeV3,
    binding: &ChainBindingV3,
) -> Result<&'a Transaction, PulseError> {
    validate_dormant_hybrid_non_genesis_reward_v3(&block.transactions, binding)
        .map_err(|error| reject(error.to_string()))
}

/// A claim is checked even when it receives neither an ordinal nor a reserve.
/// The prospective outpoint is block-bound. It is never a spendable output.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(test, derive(serde::Serialize))]
pub struct ClaimPosition {
    pub block: BlockId,
    pub claim: String,
    pub beneficiary: String,
    pub score: Option<u64>,
    pub settlement_txid: Option<String>,
    pub subsidy: u64,
    pub fees: u64,
    pub reserve: u64,
    pub economic_maturity_ns: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(test, derive(serde::Serialize))]
pub struct RewardSchedule {
    pub positions: Vec<ClaimPosition>,
    pub economic_score: u64,
    pub issued_atoms: u64,
    pub reserved_atoms: u64,
}

#[derive(Debug, Clone)]
pub struct Projection {
    pub ordinary: DormantGd08HybridOrdinaryTrialV3,
    pub rewards: RewardSchedule,
}

/// Replay one complete past, including its frozen zero-issuance genesis.
/// The caller must independently pin the chain, genesis hash and timestamp.
/// No opening rows, externally supplied roles, scores or fees are accepted.
/// Only an empty spendable root is possible throughout this short window.
pub fn inspect_pulsehash_d8_from_genesis(
    binding: &ChainBindingV3,
    genesis_ns: u64,
    tip: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    hypothesis: DormantGd08OrdinaryHypothesisV3,
) -> Result<Projection, PulseError> {
    let order = authenticated_order(
        binding,
        genesis_ns,
        tip,
        envelopes,
        DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS,
        &[],
    )?;
    let empty = UtxoState::default().compute_state_root()?;
    for block in envelopes.values() {
        if block.header.state_root != empty {
            return Err(reject("nonempty pre-maturity branch root"));
        }
    }
    project(binding, envelopes, &[], hypothesis, order)
}

// Shared with the test-only signed recovery exchange. The exchange has a
// synthetic opening row and cannot enter the zero-issuance public path.
pub(super) fn authenticated_order(
    binding: &ChainBindingV3,
    genesis_ns: u64,
    tip: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    budget: DormantNativeHybridBodyBudgetV3,
    opening: &[Utxo],
) -> Result<DormantGd08OrderPreview, PulseError> {
    let chain = binding.chain_id();
    if chain == K32_SETTLEMENT_CHAIN {
        if !(2..=MAX_DORMANT_V3_DAG_HEADERS).contains(&envelopes.len()) || !opening.is_empty() {
            return Err(reject("expected bounded K=32 history from zero issuance"));
        }
    } else if !(2..=33).contains(&envelopes.len()) {
        return Err(reject("expected 1..32 D=8 blocks after genesis"));
    }
    let genesis = dormant_native_genesis_envelope_v3_ns(chain, genesis_ns)?;
    let root = &genesis.hash;
    if root != &hex::encode(binding.genesis_hash()) || !envelopes.contains_key(root) {
        return Err(reject("missing or foreign D=8 genesis"));
    }
    let headers = checked_headers(binding, envelopes, budget, opening)?;
    let input: Vec<_> = headers
        .iter()
        .filter(|(id, _)| *id != root)
        .map(|(_, header)| header.clone())
        .collect();
    let profile = CpuProfile::new(chain)?;
    let trial = derive_pulsehash_d8_ghostdag_study(&profile, root, &genesis.header, &input)?;
    order_replayed_study(chain, root, tip, &headers, &trial)
}

fn add(left: u64, right: u64) -> Result<u64, PulseError> {
    left.checked_add(right)
        .ok_or_else(|| reject("D=8 monetary overflow"))
}

pub(super) fn project(
    binding: &ChainBindingV3,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    opening: &[Utxo],
    hypothesis: DormantGd08OrdinaryHypothesisV3,
    order: DormantGd08OrderPreview,
) -> Result<Projection, PulseError> {
    if binding.chain_id() == K32_SETTLEMENT_CHAIN
        && hypothesis != DormantGd08OrdinaryHypothesisV3::EligibleOnly
    {
        return Err(reject("K=32 settlement requires eligible-only accounting"));
    }
    let ordinary = account_ordinary(binding, envelopes, opening, hypothesis, order)?;
    let tip = ordinary
        .ordered
        .last()
        .ok_or_else(|| reject("missing D=8 tip"))?;
    if ordinary.state_root != envelopes[&tip.block_hash].header.state_root {
        return Err(reject("D=8 ordinary tip root mismatch"));
    }
    if ordinary.ordered.len() != ordinary.fees_by_block.len() {
        return Err(reject("incomplete D=8 fee attribution"));
    }
    let cadence = &PRODUCTION_CADENCE_V3;
    let mut score = 0_u64;
    let mut issued = 0_u64;
    let mut reserved = 0_u64;
    let mut positions = Vec::with_capacity(ordinary.ordered.len());
    for (block, (owner, fees)) in ordinary.ordered.iter().zip(&ordinary.fees_by_block) {
        let id = &block.block_hash;
        if owner != id {
            return Err(reject("misassigned D=8 fee"));
        }
        let claim = reward_claim(&envelopes[id], binding)?;
        let mut position = ClaimPosition {
            block: id.clone(),
            claim: claim.txid.clone(),
            beneficiary: claim.outputs[0].address.clone(),
            score: None,
            settlement_txid: None,
            subsidy: 0,
            fees: *fees,
            reserve: 0,
            economic_maturity_ns: None,
        };
        if ordinary.hypothesis == DormantGd08OrdinaryHypothesisV3::EligibleOnly
            && block.role == DormantGd08Role::MergeRed
        {
            if *fees != 0 {
                return Err(reject("excluded red earned fees"));
            }
        } else {
            score = add(score, 1)?;
            let subsidy = subsidy_atoms_for_score(score, cadence)
                .map_err(|error| reject(error.to_string()))?;
            let time = economic_time_ns_for_score(score, cadence)
                .map_err(|error| reject(error.to_string()))?;
            let maturity = time
                .checked_add(COINBASE_MATURITY_NS)
                .and_then(|ns| u64::try_from(ns).ok())
                .ok_or_else(|| reject("D=8 maturity overflow"))?;
            let outpoint = settlement_outpoint_v3(binding.chain_id(), id, &claim.txid);
            position.score = Some(score);
            position.settlement_txid = Some(outpoint.txid);
            position.subsidy = subsidy;
            position.reserve = add(subsidy, *fees)?;
            position.economic_maturity_ns = Some(maturity);
            issued = add(issued, subsidy)?;
            reserved = add(reserved, position.reserve)?;
        }
        positions.push(position);
    }
    // Never extend a pre-maturity projection across the release boundary.
    if economic_maturity_reached(1, score, cadence).map_err(|error| reject(error.to_string()))? {
        return Err(reject("D=8 replay requires finality and mature settlement"));
    }
    let scheduled =
        total_supply_atoms_for_score(score, cadence).map_err(|error| reject(error.to_string()))?;
    if issued != scheduled
        || reserved != add(issued, ordinary.total_fee)?
        || add(ordinary.balance, reserved)? != add(ordinary.opening_balance, issued)?
    {
        return Err(reject("D=8 reward reserve or supply mismatch"));
    }
    Ok(Projection {
        ordinary,
        rewards: RewardSchedule {
            positions,
            economic_score: score,
            issued_atoms: issued,
            reserved_atoms: reserved,
        },
    })
}

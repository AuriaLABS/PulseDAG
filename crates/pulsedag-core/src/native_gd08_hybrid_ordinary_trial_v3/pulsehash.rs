//! Offline matrix/Q64/D=8 replay. The pinned K=32 integration identity
//! enforces eligible-only settlement on a bounded DAG. Historical K=3
//! comparisons retain both hypotheses. Only a fixed prefix can continue
//! through the first two maturities. No live storage or startup authority.

use super::*;
use crate::native_ghostdag_policy_candidate_v3::compare_d8_pair_work;
use crate::{
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    monetary_v3::{
        economic_maturity_reached, economic_time_ns_for_score, subsidy_atoms_for_score,
        total_supply_atoms_for_score, COINBASE_MATURITY_NS, PRODUCTION_CADENCE_V3,
    },
    native_gd08_order_kernel_v3::{
        authenticated_order_digest, order_replayed_study, DormantGd08AnchorSlot,
    },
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
    let order = zero_issuance_order(binding, genesis_ns, tip, envelopes)?;
    let prefix = project(binding, envelopes, &[], hypothesis, order.clone())?;
    maturity::FirstMaturity::from_prefix(binding, envelopes, tip, prefix, order)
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
    let order = zero_issuance_order(binding, genesis_ns, tip, envelopes)?;
    project(binding, envelopes, &[], hypothesis, order)
}

fn zero_issuance_order(
    binding: &ChainBindingV3,
    genesis_ns: u64,
    tip: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
) -> Result<DormantGd08OrderPreview, PulseError> {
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
    Ok(order)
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

/// Compare independently mined Python graphs with the native selector and
/// both GD-08 hypotheses. No opening coins or role assignments enter replay.
#[cfg(test)]
#[test]
#[ignore = "requires the Python D=8 red-clock exchange"]
fn matched_work_red_clocks() {
    use serde::Deserialize;
    use sha2::{Digest, Sha256};

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Case {
        blocks: Vec<BlockEnvelopeV3>,
        order: String,
        red: Vec<BlockId>,
        score: u64,
        issued: [u64; 2],
        blue_work: String,
    }

    let path = std::env::var("PULSEDAG_RED_CLOCK_EXCHANGE").unwrap();
    let bytes = std::fs::read(path).unwrap();
    // Pin every proof and expected result, including the two distinct
    // topologies that happen to yield the same score and issuance.
    assert_eq!(
        hex::encode(Sha256::digest(&bytes)),
        "7dc1cef2b3a3fbb9715314277e68ef6f810cd341cb07ed832bab26aa507defda"
    );
    let cases: Vec<Case> = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(cases.len(), 35);
    let pins: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../docs/fixtures/pulsehash_v1_1_atomic_d8.json"
    ))
    .unwrap();
    let chain = pins["chain"].as_str().unwrap();
    let ns = pins["genesis"]["timestamp_ns"].as_u64().unwrap();
    let genesis = dormant_native_genesis_envelope_v3_ns(chain, ns).unwrap();
    assert_eq!(pins["root"], genesis.hash);
    let hash = hex::decode(&genesis.hash).unwrap().try_into().unwrap();
    let binding = ChainBindingV3::new(chain, hash).unwrap();
    let profile = CpuProfile::new(chain).unwrap();
    let mut schedule = None;
    for (index, case) in cases.into_iter().enumerate() {
        let tip = case.blocks.last().unwrap().hash.clone();
        let mut headers: Vec<_> = case.blocks.iter().map(|b| b.header.clone()).collect();
        if index < 31 {
            assert_eq!(headers.len(), index + 2);
            assert_eq!(case.red.len(), (index + 1).saturating_sub(4));
        } else {
            assert_eq!(headers.len(), 32);
            assert_eq!(case.score, [32, 28, 28, 26][index - 31]);
            let times_and_bits: Vec<_> = headers
                .iter()
                .map(|h| (h.timestamp_ns, h.difficulty))
                .collect();
            assert_ne!(times_and_bits[0].1, times_and_bits[31].1);
            assert_eq!(
                schedule.get_or_insert_with(|| times_and_bits.clone()),
                &times_and_bits
            );
        }
        let derive = |input: &[BlockHeaderV3]| {
            derive_pulsehash_d8_ghostdag_study(&profile, &genesis.hash, &genesis.header, input)
                .unwrap()
        };
        let trial = derive(&headers);
        headers.reverse();
        assert_eq!(derive(&headers), trial);
        assert_eq!(trial.blocks[&tip].blue_work.decimal(), case.blue_work);
        assert_eq!(trial.blocks[&tip].blue_score, case.score);
        let mut blocks = BTreeMap::from([(genesis.hash.clone(), genesis.clone())]);
        for block in case.blocks {
            assert!(blocks.insert(block.hash.clone(), block).is_none());
        }
        use DormantGd08OrdinaryHypothesisV3::{AllEnvelopes, EligibleOnly};
        for (policy, issued) in [AllEnvelopes, EligibleOnly].into_iter().zip(case.issued) {
            let view =
                inspect_pulsehash_d8_from_genesis(&binding, ns, &tip, &blocks, policy).unwrap();
            assert_eq!(view.ordinary.order_digest, case.order);
            assert_eq!(view.ordinary.ordered.len(), headers.len());
            assert_eq!(view.rewards.positions.len(), headers.len());
            assert_eq!(view.ordinary.total_fee, 0);
            assert!(view.ordinary.final_rows.is_empty());
            let mut reds = Vec::new();
            for (slot, reward) in view.ordinary.ordered.iter().zip(&view.rewards.positions) {
                let red = slot.role == DormantGd08Role::MergeRed;
                if red {
                    reds.push(slot.block_hash.clone());
                }
                let excluded = red && policy == EligibleOnly;
                assert_eq!(reward.block, slot.block_hash);
                assert_eq!(reward.fees, 0);
                assert_eq!(reward.subsidy, reward.reserve);
                assert_eq!(reward.score.is_none(), excluded);
                assert_eq!(reward.settlement_txid.is_none(), excluded);
                assert_eq!(reward.economic_maturity_ns.is_none(), excluded);
                assert_eq!(reward.reserve == 0, excluded);
            }
            assert_eq!(reds, case.red);
            let count = if policy == EligibleOnly {
                case.score
            } else {
                headers.len() as u64
            };
            assert_eq!(view.rewards.economic_score, count);
            assert_eq!(view.rewards.issued_atoms, issued);
            assert_eq!(view.rewards.reserved_atoms, issued);
        }
    }
}

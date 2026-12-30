//! Strictly bounded, DORMANT native monetary replay for a LINEAR prefix.
//!
//! Actual native envelopes, authenticated GD08 order, zero-funded genesis,
//! signed spends, maturity at end of score, block-bound reward outpoints and
//! every committed UTXO root. No legacy Block or OrderedDagV2. Deliberately
//! reject forks/conflicts until the native merge-set economic policy is frozen.
//! The cadence/K inputs are trial inputs, not authorization or finality proof.
//! No production caller, persistence writer, checkpoint or network activation.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::Read,
};

use crate::{
    block_envelope_v3::{validate_dormant_native_v3_monetary_body_preflight, BlockEnvelopeV3},
    errors::PulseError,
    genesis_v3::verify_dormant_native_genesis_freeze_v3_ns,
    header_v3::BlockHeaderV3,
    monetary_v3::{
        economic_maturity_reached, monetary_cadence_fingerprint_v3, subsidy_atoms_for_score,
        total_supply_atoms_for_score, MonetaryCadenceSegment,
    },
    native_gd08_order_kernel_v3::derive_dormant_native_gd08_order_from_ghostdag_trial,
    native_gd08_signed_utxo_trial_v3::verify_full_signed_spend,
    native_v3_checkpoint_external_signature::{
        NativeV3CheckpointSignedClaim, NativeV3ExternallyTrustedCheckpointPin,
        NativeV3PreviousAuthenticatedPosition,
    },
    native_v3_checkpoint_snapshot_bytes_trial::{
        read_dormant_verified_checkpoint_bytes, DormantVerifiedCheckpointBytes,
        DormantVerifiedHybridCheckpointBytes,
    },
    reward_settlement_v3::{settlement_outpoint_v3, validate_reward_claim_transaction_v3},
    state::UtxoState,
    types::{BlockId, OutPoint, Utxo},
};

const MAX_TRIAL_BLOCKS: usize = 128;
const MAX_TRIAL_MERGE_PARENTS: usize = 8;
const MAX_TRIAL_CADENCE_SEGMENTS: usize = 128;
const MAX_TRIAL_ORDINARY_ITEMS: usize = 8192;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DormantNativeLinearMonetaryReportV3 {
    pub order_digest: String,
    /// Binds the entire validated trial schedule, including future segments.
    pub cadence_fingerprint: String,
    pub state_root: String,
    pub monetary_score: u64,
    pub total_subsidy_atoms: u64,
    pub pending_reward_atoms: u64,
    pub spendable_atoms: u64,
    pub mature_rewards: usize,
    pub applied_transfers: usize,
}

fn invalid(why: impl Into<String>) -> PulseError {
    PulseError::InvalidBlock(format!(
        "UNAPPROVED native linear monetary trial: {}",
        why.into()
    ))
}

fn insert_coin(state: &mut UtxoState, coin: Utxo) -> Result<(), PulseError> {
    if state.utxos.contains_key(&coin.outpoint) {
        return Err(invalid("duplicate settlement or transfer outpoint"));
    }
    state
        .address_index
        .entry(coin.address.clone())
        .or_default()
        .push(coin.outpoint.clone());
    state.utxos.insert(coin.outpoint.clone(), coin);
    Ok(())
}

fn apply_verified_transfer(
    state: &mut UtxoState,
    created: &mut BTreeSet<OutPoint>,
    tx: &crate::types::Transaction,
    chain_id: &str,
    height: u64,
) -> Result<(), PulseError> {
    let mut view = BTreeMap::new();
    for input in &tx.inputs {
        let coin = state
            .utxos
            .get(&input.previous_output)
            .ok_or_else(|| invalid("missing or spent input"))?;
        view.insert(input.previous_output.clone(), coin.clone());
    }
    verify_full_signed_spend(tx, chain_id, &view)?;
    for input in &tx.inputs {
        let coin = state
            .utxos
            .remove(&input.previous_output)
            .ok_or_else(|| invalid("duplicate input"))?;
        if let Some(index) = state.address_index.get_mut(&coin.address) {
            index.retain(|outpoint| outpoint != &coin.outpoint);
        }
    }
    for (i, output) in tx.outputs.iter().enumerate() {
        let outpoint = OutPoint {
            txid: tx.txid.clone(),
            index: u32::try_from(i).map_err(|_| invalid("output index overflow"))?,
        };
        if !created.insert(outpoint.clone()) {
            return Err(invalid("repeated output history"));
        }
        insert_coin(
            state,
            Utxo {
                outpoint,
                address: output.address.clone(),
                amount: output.amount,
                coinbase: false,
                height,
            },
        )?;
    }
    Ok(())
}

/// GD-08 rule 3 for an immature reward (owner decision, 2026-12-28): a fully signed
/// spend whose only unavailable inputs are pending rewards is skipped on its own, pays
/// no fee, and leaves its block valid. Returns false when the ordinary path must decide.
///
/// `settled` is the economic score already closed before the spending block. A reward
/// that has matured by then but was not released by this trial is unsupported, not
/// immature. Outputs of a skipped spend are not tracked: their spends fail closed.
fn is_immature_reward_spend(
    state: &UtxoState,
    pending: &VecDeque<(u64, Utxo)>,
    tx: &crate::types::Transaction,
    chain_id: &str,
    settled: u64,
    cadence: &[MonetaryCadenceSegment],
) -> Result<bool, PulseError> {
    let mut view = BTreeMap::new();
    let mut immature = false;
    for input in &tx.inputs {
        let outpoint = &input.previous_output;
        let coin = if let Some(coin) = state.utxos.get(outpoint) {
            coin
        } else if let Some((origin, coin)) =
            pending.iter().find(|(_, coin)| &coin.outpoint == outpoint)
        {
            if economic_maturity_reached(*origin, settled, cadence)
                .map_err(|e| invalid(e.to_string()))?
            {
                return Err(invalid("matured reward not released before this position"));
            }
            immature = true;
            coin
        } else {
            return Ok(false);
        };
        view.insert(outpoint.clone(), coin.clone());
    }
    if immature {
        verify_full_signed_spend(tx, chain_id, &view)?;
    }
    Ok(immature)
}

/// Keep the identity of a skipped spend in the created-output history, which every
/// checkpoint commits to, so that no later block can repeat it. Two merged siblings
/// may both carry it.
fn remember_skipped(
    created: &mut BTreeSet<OutPoint>,
    tx: &crate::types::Transaction,
    sibling: bool,
) -> Result<(), PulseError> {
    for index in 0..tx.outputs.len() {
        let fresh = created.insert(OutPoint {
            txid: tx.txid.clone(),
            index: u32::try_from(index).map_err(|_| invalid("output index overflow"))?,
        });
        if !fresh && !sibling {
            return Err(invalid("repeated output history"));
        }
    }
    Ok(())
}

/// Rebuild from the full pinned genesis; no caller-supplied balances.
/// Outputs are diagnostics only. Reject any unsupported nonlinear history,
/// missing input, duplicate spend, bad signature or root mismatch. A signed spend of an
/// immature reward is skipped without rejecting its block.
/// Apply ordinary spends before end-of-score maturity; rewards mature only
/// under the explicit trial economic schedule, never wall time or header height.
pub fn inspect_dormant_native_linear_monetary_trial(
    chain_id: &str,
    genesis_ns: u64,
    trusted_genesis: &str,
    tip: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    cadence: &[MonetaryCadenceSegment],
) -> Result<DormantNativeLinearMonetaryReportV3, PulseError> {
    Ok(replay_linear_state(
        chain_id,
        genesis_ns,
        trusted_genesis,
        tip,
        envelopes,
        cadence,
    )?
    .report)
}

#[derive(Clone)]
struct LinearReplayState {
    report: DormantNativeLinearMonetaryReportV3,
    state: UtxoState,
    created: BTreeSet<OutPoint>,
    pending: VecDeque<(u64, Utxo)>,
}

fn replay_linear_state(
    chain_id: &str,
    genesis_ns: u64,
    trusted_genesis: &str,
    tip: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    cadence: &[MonetaryCadenceSegment],
) -> Result<LinearReplayState, PulseError> {
    if envelopes.is_empty() || envelopes.len() > MAX_TRIAL_BLOCKS {
        return Err(invalid("unsupported bounded prefix length"));
    }
    if cadence.len() > MAX_TRIAL_CADENCE_SEGMENTS {
        return Err(invalid("trial cadence budget exceeded"));
    }
    // Validate even a genesis-only prefix; the replay loop may never execute.
    let cadence_fingerprint =
        monetary_cadence_fingerprint_v3(cadence).map_err(|e| invalid(e.to_string()))?;
    let genesis = envelopes
        .get(trusted_genesis)
        .ok_or_else(|| invalid("missing frozen genesis"))?;
    verify_dormant_native_genesis_freeze_v3_ns(genesis, chain_id, genesis_ns, trusted_genesis)?;
    let mut headers = BTreeMap::new();
    let mut item_count = 0usize;
    for (hash, envelope) in envelopes {
        if hash != &envelope.hash {
            return Err(invalid("incorrect envelope map key"));
        }
        validate_dormant_native_v3_monetary_body_preflight(envelope, chain_id)?;
        if hash != trusted_genesis && envelope.header.parents.len() != 1 {
            return Err(invalid("multiparent monetary policy not frozen"));
        }
        for tx in envelope.transactions.iter().skip(1) {
            item_count = item_count
                .checked_add(1)
                .and_then(|n| n.checked_add(tx.inputs.len()))
                .and_then(|n| n.checked_add(tx.outputs.len()))
                .ok_or_else(|| invalid("transaction budget overflow"))?;
            if item_count > MAX_TRIAL_ORDINARY_ITEMS {
                return Err(invalid("transaction budget exceeded"));
            }
        }
        headers.insert(hash.clone(), envelope.header.clone());
    }
    // K=0 here has no anticone effect: only one parent per reachable block,
    // and the ordered set must cover the entire supplied corpus.
    let order = derive_dormant_native_gd08_order_from_ghostdag_trial(
        chain_id,
        genesis_ns,
        trusted_genesis,
        tip,
        &headers,
        0,
    )?;
    if order.ordered.len() != envelopes.len() {
        return Err(invalid("unrelated or competing blocks in linear trial"));
    }
    let state = UtxoState::default();
    let genesis_root = state.compute_state_root_v3()?;
    if genesis_root != genesis.header.state_root {
        return Err(invalid("genesis must have zero issuance"));
    }
    let mut replay = LinearReplayState {
        report: DormantNativeLinearMonetaryReportV3 {
            order_digest: order.digest,
            cadence_fingerprint,
            state_root: genesis_root,
            monetary_score: 0,
            total_subsidy_atoms: 0,
            pending_reward_atoms: 0,
            spendable_atoms: 0,
            mature_rewards: 0,
            applied_transfers: 0,
        },
        state,
        created: BTreeSet::new(),
        pending: VecDeque::new(),
    };
    for (index, hash) in order.ordered.iter().enumerate().skip(1) {
        let score = u64::try_from(index).map_err(|_| invalid("score overflow"))?;
        let block = &envelopes[hash];
        if block.header.parents.as_slice() != [order.ordered[index - 1].clone()] {
            return Err(invalid("nonlinear canonical prefix"));
        }
        apply_linear_trial_block(&mut replay, chain_id, block, score, cadence)?;
    }
    Ok(replay)
}

// Private monetary step for an already authenticated, contiguous linear
// order. The caller must verify ancestry, PoW, body and cadence first.
// Never use this as a standalone block admission API.
fn apply_linear_trial_block(
    replay: &mut LinearReplayState,
    chain_id: &str,
    block: &BlockEnvelopeV3,
    score: u64,
    cadence: &[MonetaryCadenceSegment],
) -> Result<(), PulseError> {
    if replay.report.monetary_score.checked_add(1) != Some(score) {
        return Err(invalid("noncontiguous monetary score"));
    }
    let claim = block
        .transactions
        .first()
        .ok_or_else(|| invalid("missing reward claim"))?;
    validate_reward_claim_transaction_v3(claim, chain_id).map_err(|e| invalid(e.to_string()))?;
    let mut fees = 0_u64;
    for tx in block.transactions.iter().skip(1) {
        if is_immature_reward_spend(
            &replay.state,
            &replay.pending,
            tx,
            chain_id,
            replay.report.monetary_score,
            cadence,
        )? {
            remember_skipped(&mut replay.created, tx, false)?;
            continue;
        }
        apply_verified_transfer(
            &mut replay.state,
            &mut replay.created,
            tx,
            chain_id,
            block.header.height,
        )?;
        fees = fees
            .checked_add(tx.fee)
            .ok_or_else(|| invalid("fee overflow"))?;
        replay.report.applied_transfers += 1;
    }
    let subsidy = subsidy_atoms_for_score(score, cadence).map_err(|e| invalid(e.to_string()))?;
    let issued = replay
        .report
        .total_subsidy_atoms
        .checked_add(subsidy)
        .ok_or_else(|| invalid("issuance overflow"))?;
    let amount = subsidy
        .checked_add(fees)
        .ok_or_else(|| invalid("reward overflow"))?;
    let outpoint = settlement_outpoint_v3(chain_id, &block.hash, &claim.txid);
    if !replay.created.insert(outpoint.clone()) {
        return Err(invalid("repeated reward outpoint"));
    }
    replay.pending.push_back((
        score,
        Utxo {
            outpoint,
            address: claim.outputs[0].address.clone(),
            amount,
            coinbase: true,
            height: block.header.height,
        },
    ));
    while let Some((reward_score, _)) = replay.pending.front() {
        if !economic_maturity_reached(*reward_score, score, cadence)
            .map_err(|e| invalid(e.to_string()))?
        {
            break;
        }
        let (_, coin) = replay.pending.pop_front().expect("checked nonempty queue");
        if coin.amount != 0 {
            insert_coin(&mut replay.state, coin)?;
        }
        replay.report.mature_rewards += 1;
    }
    let spendable: u128 = replay
        .state
        .utxos
        .values()
        .map(|coin| u128::from(coin.amount))
        .sum();
    let reserved: u128 = replay
        .pending
        .iter()
        .map(|(_, coin)| u128::from(coin.amount))
        .sum();
    let scheduled =
        total_supply_atoms_for_score(score, cadence).map_err(|e| invalid(e.to_string()))?;
    if issued != scheduled || spendable + reserved != u128::from(scheduled) {
        return Err(invalid(
            "issued supply differs from UTXO plus pending rewards",
        ));
    }
    let root = replay.state.compute_state_root_v3()?;
    if root != block.header.state_root {
        return Err(invalid("native committed state root mismatch"));
    }
    replay.report.monetary_score = score;
    replay.report.total_subsidy_atoms = issued;
    replay.report.spendable_atoms =
        u64::try_from(spendable).map_err(|_| invalid("spendable overflow"))?;
    replay.report.pending_reward_atoms =
        u64::try_from(reserved).map_err(|_| invalid("pending overflow"))?;
    replay.report.state_root = root;
    Ok(())
}

/// Offline commitment to the complete bounded replay state, not a snapshot
/// encoding, signature, approved policy, or permission to discard history.
/// In particular, equal spendable roots alone do not establish equivalence.
pub fn inspect_dormant_native_linear_checkpoint_commitment(
    chain_id: &str,
    genesis_ns: u64,
    trusted_genesis: &str,
    tip: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    cadence: &[MonetaryCadenceSegment],
) -> Result<String, PulseError> {
    let replay = replay_linear_state(
        chain_id,
        genesis_ns,
        trusted_genesis,
        tip,
        envelopes,
        cadence,
    )?;
    Ok(linear_checkpoint_commitment(
        chain_id,
        genesis_ns,
        trusted_genesis,
        tip,
        &replay,
    ))
}

fn linear_checkpoint_commitment(
    chain_id: &str,
    genesis_ns: u64,
    genesis: &str,
    tip: &str,
    replay: &LinearReplayState,
) -> String {
    use sha2::{Digest, Sha256};

    fn field(hash: &mut Sha256, value: &str) {
        hash.update((value.len() as u64).to_le_bytes());
        hash.update(value.as_bytes());
    }

    fn outpoint(hash: &mut Sha256, value: &OutPoint) {
        field(hash, &value.txid);
        hash.update(value.index.to_le_bytes());
    }

    let mut hash = Sha256::new();
    hash.update(b"PulseDAG:UNAPPROVED:linear-checkpoint-monetary:v1");
    field(&mut hash, chain_id);
    hash.update(genesis_ns.to_le_bytes());
    field(&mut hash, genesis);
    field(&mut hash, tip);
    field(
        &mut hash,
        crate::monetary_v3::MONETARY_POLICY_FINGERPRINT_V3,
    );
    field(&mut hash, &replay.report.cadence_fingerprint);
    field(&mut hash, &replay.report.order_digest);
    field(&mut hash, &replay.report.state_root);
    for value in [
        replay.report.monetary_score,
        replay.report.total_subsidy_atoms,
        replay.report.spendable_atoms,
        replay.report.pending_reward_atoms,
        replay.report.mature_rewards as u64,
        replay.report.applied_transfers as u64,
    ] {
        hash.update(value.to_le_bytes());
    }
    hash.update((replay.created.len() as u64).to_le_bytes());
    for created in &replay.created {
        outpoint(&mut hash, created);
    }
    hash.update((replay.pending.len() as u64).to_le_bytes());
    for (score, coin) in &replay.pending {
        hash.update(score.to_le_bytes());
        outpoint(&mut hash, &coin.outpoint);
        field(&mut hash, &coin.address);
        hash.update(coin.amount.to_le_bytes());
        hash.update([u8::from(coin.coinbase)]);
        hash.update(coin.height.to_le_bytes());
    }
    hex::encode(hash.finalize())
}

/// Evidence for the individual direct parents of a single candidate merge.
/// Each report is branch-local, NOT an aggregate balance or merge settlement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DormantNativeMergeParentReportV3 {
    pub candidate_hash: BlockId,
    pub order_digest: String,
    pub ordered_blocks: Vec<BlockId>,
    pub parent_reports: BTreeMap<BlockId, DormantNativeLinearMonetaryReportV3>,
    /// Distinct authenticated transaction IDs spending the same outpoint in
    /// separately verified parent histories. No winner or fee is authorized.
    pub competing_spends: BTreeMap<OutPoint, BTreeSet<String>>,
}

/// Authenticate a bounded merge candidate and independently rebuild every
/// direct parent's linear past from frozen genesis. Competing spends may be
/// valid on separate branches; their balances MUST NOT be added together.
/// The merge's own committed state root, rewards and conflict winners remain
/// unverified. Reject nested merges rather than invent an economic policy.
pub fn inspect_dormant_native_merge_parent_linear_trials(
    chain_id: &str,
    genesis_ns: u64,
    trusted_genesis: &str,
    candidate: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    cadence: &[MonetaryCadenceSegment],
    trial_k: usize,
) -> Result<DormantNativeMergeParentReportV3, PulseError> {
    if envelopes.is_empty() || envelopes.len() > MAX_TRIAL_BLOCKS {
        return Err(invalid("unsupported bounded merge corpus length"));
    }
    let merge = envelopes
        .get(candidate)
        .ok_or_else(|| invalid("missing merge candidate"))?;
    if !(2..=MAX_TRIAL_MERGE_PARENTS).contains(&merge.header.parents.len()) {
        return Err(invalid("unsupported direct merge parent count"));
    }
    let mut headers = BTreeMap::new();
    let mut item_count = 0usize;
    for (hash, envelope) in envelopes {
        if hash != &envelope.hash {
            return Err(invalid("incorrect envelope map key"));
        }
        for tx in envelope.transactions.iter().skip(1) {
            item_count = item_count
                .checked_add(1)
                .and_then(|n| n.checked_add(tx.inputs.len()))
                .and_then(|n| n.checked_add(tx.outputs.len()))
                .ok_or_else(|| invalid("transaction budget overflow"))?;
            if item_count > MAX_TRIAL_ORDINARY_ITEMS {
                return Err(invalid("transaction budget exceeded"));
            }
        }
        validate_dormant_native_v3_monetary_body_preflight(envelope, chain_id)?;
        headers.insert(hash.clone(), envelope.header.clone());
    }
    let order = derive_dormant_native_gd08_order_from_ghostdag_trial(
        chain_id,
        genesis_ns,
        trusted_genesis,
        candidate,
        &headers,
        trial_k,
    )?;
    if order.ordered.len() != envelopes.len() {
        return Err(invalid("unrelated blocks in merge trial"));
    }
    let mut parent_reports = BTreeMap::new();
    let mut competing_spends: BTreeMap<OutPoint, BTreeSet<String>> = BTreeMap::new();
    let mut inspected_blocks = BTreeSet::new();
    for parent in &merge.header.parents {
        let mut prefix = BTreeMap::new();
        let mut next = parent.clone();
        loop {
            let envelope = envelopes
                .get(&next)
                .ok_or_else(|| invalid("missing parent branch envelope"))?;
            if prefix.insert(next.clone(), envelope.clone()).is_some() {
                return Err(invalid("cycle in parent branch"));
            }
            if next == trusted_genesis {
                break;
            }
            if envelope.header.parents.len() != 1 {
                return Err(invalid("nested merge monetary policy not frozen"));
            }
            next = envelope.header.parents[0].clone();
        }
        let report = inspect_dormant_native_linear_monetary_trial(
            chain_id,
            genesis_ns,
            trusted_genesis,
            parent,
            &prefix,
            cadence,
        )?;
        // Collect only after successful monetary replay; shared ancestors are
        // inspected once, and repeated identical txids are not distinct spends.
        for (hash, envelope) in &prefix {
            if inspected_blocks.insert(hash.clone()) {
                for tx in envelope.transactions.iter().skip(1) {
                    for input in &tx.inputs {
                        competing_spends
                            .entry(input.previous_output.clone())
                            .or_default()
                            .insert(tx.txid.clone());
                    }
                }
            }
        }
        if parent_reports.insert(parent.clone(), report).is_some() {
            return Err(invalid("duplicate merge parent"));
        }
    }
    competing_spends.retain(|_, txids| txids.len() > 1);
    Ok(DormantNativeMergeParentReportV3 {
        candidate_hash: candidate.clone(),
        order_digest: order.digest,
        ordered_blocks: order.ordered,
        parent_reports,
        competing_spends,
    })
}

/// Hypothetical all-position reward accounting; not a settled or spendable coin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DormantNativeSiblingRewardPositionV3 {
    pub block_hash: BlockId,
    pub score: u64,
    pub outpoint: OutPoint,
    pub beneficiary: String,
    pub subsidy_atoms: u64,
    pub accepted_fees_atoms: u64,
    pub claim_atoms: u64,
    /// Economic time only, without finality or a state transition.
    pub economic_maturity_at_candidate: bool,
}

/// Ordinary fee attribution and hypothetical economic-time reward projection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DormantNativeSiblingFeeTrialV3 {
    pub policy: DormantNativeEconomicOrdinalPolicyV3,
    pub order_digest: String,
    pub accepted: Vec<(BlockId, String)>,
    pub skipped: Vec<(BlockId, String)>,
    /// Transactions excluded by the explicit color policy, not conflict losers.
    pub excluded_by_policy: Vec<(BlockId, String)>,
    pub fees_by_block: BTreeMap<BlockId, u64>,
    pub total_fees: u64,
    pub opening_state_root: String,
    pub ordinary_only_state_root: String,
    pub opening_spendable_atoms: u64,
    pub remaining_spendable_atoms: u64,
    pub unchanged_pending_reward_atoms: u64,
    /// Hypothetical reward positions under the explicitly supplied trial.
    /// No approved eligibility, finality, spendability or merge root.
    pub hypothetical_reward_positions: Vec<DormantNativeSiblingRewardPositionV3>,
    pub hypothetical_total_issued_atoms: u64,
    /// Includes prior pending amounts and all new claims, before any maturity.
    pub hypothetical_reward_reserve_before_maturity_atoms: u64,
    /// Economic-time-only projection after all ordinary spends. No finality
    /// or actual merge-header commitment is checked by this experiment.
    pub hypothetical_post_maturity_state_root: String,
    pub hypothetical_post_maturity_spendable_atoms: u64,
    pub hypothetical_post_maturity_pending_atoms: u64,
    pub hypothetical_newly_matured_rewards: usize,
}

/// Restricted experiment: all direct parents are siblings of the same linear
/// prefix, each sibling transfer spends mature prefix inputs or earlier
/// ordinary outputs in its independently verified branch. The merge may
/// spend the resulting accepted ordinary UTXOs, before any
/// new reward maturity. Independently verify every parent before
/// applying first-in-GD08-order
/// conflict selection. All siblings (including reds) participate in THIS
/// trial; this is not an approved GD08 color, reward or finality policy.
/// A losing transaction consumes no inputs and earns no fees. Never use this
/// result as monetary admission or as a verified merge UTXO root.
pub fn inspect_dormant_native_sibling_fee_trial(
    chain_id: &str,
    genesis_ns: u64,
    trusted_genesis: &str,
    candidate: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    cadence: &[MonetaryCadenceSegment],
    trial_k: usize,
) -> Result<DormantNativeSiblingFeeTrialV3, PulseError> {
    inspect_dormant_native_sibling_fee_trial_with_policy(
        chain_id,
        genesis_ns,
        trusted_genesis,
        candidate,
        envelopes,
        cadence,
        DormantNativeEconomicSchedulePolicyV3 {
            trial_k,
            ordinal_policy: DormantNativeEconomicOrdinalPolicyV3::AllOrderedBlocks,
        },
    )
}

/// Compare the all-position experiment with a deliberately restricted
/// selected-and-blue-only alternative: red blocks contribute neither
/// economic time nor transactions, fees or settlement outpoints.
/// All branches must still independently pass full linear replay.
/// These alternatives are UNAPPROVED; neither implies live admission.
pub fn inspect_dormant_native_sibling_fee_trial_with_policy(
    chain_id: &str,
    genesis_ns: u64,
    trusted_genesis: &str,
    candidate: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    cadence: &[MonetaryCadenceSegment],
    policy: DormantNativeEconomicSchedulePolicyV3,
) -> Result<DormantNativeSiblingFeeTrialV3, PulseError> {
    replay_dormant_sibling_fee_trial(
        chain_id,
        genesis_ns,
        trusted_genesis,
        candidate,
        envelopes,
        cadence,
        policy,
    )
    .map(|(report, _)| report)
}

fn replay_dormant_sibling_fee_trial(
    chain_id: &str,
    genesis_ns: u64,
    trusted_genesis: &str,
    candidate: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    cadence: &[MonetaryCadenceSegment],
    policy: DormantNativeEconomicSchedulePolicyV3,
) -> Result<(DormantNativeSiblingFeeTrialV3, LinearReplayState), PulseError> {
    let verified = inspect_dormant_native_merge_parent_linear_trials(
        chain_id,
        genesis_ns,
        trusted_genesis,
        candidate,
        envelopes,
        cadence,
        policy.trial_k,
    )?;
    let headers = envelopes
        .iter()
        .map(|(hash, body)| (hash.clone(), body.header.clone()))
        .collect();
    let schedule = inspect_dormant_native_economic_schedule(
        chain_id,
        genesis_ns,
        trusted_genesis,
        candidate,
        &headers,
        cadence,
        policy,
    )?;
    if schedule.order_digest != verified.order_digest {
        return Err(invalid("sibling schedule order mismatch"));
    }
    let merge = &envelopes[candidate];
    let mut common_parent = None;
    for hash in &merge.header.parents {
        let sibling = &envelopes[hash];
        if sibling.header.parents.len() != 1 {
            return Err(invalid("unsupported sibling fee trial shape"));
        }
        let parent = &sibling.header.parents[0];
        if common_parent.is_some_and(|previous| previous != parent) {
            return Err(invalid("siblings must share one verified parent"));
        }
        common_parent = Some(parent);
    }

    let common_parent = common_parent.ok_or_else(|| invalid("missing common parent"))?;
    let prefix = envelopes
        .iter()
        .filter(|(hash, _)| *hash != candidate && !verified.parent_reports.contains_key(*hash))
        .map(|(hash, body)| (hash.clone(), body.clone()))
        .collect();
    let opening = replay_linear_state(
        chain_id,
        genesis_ns,
        trusted_genesis,
        common_parent,
        &prefix,
        cadence,
    )?;
    reconcile_verified_siblings(chain_id, candidate, envelopes, cadence, &schedule, opening)
}

// Private transition shared only by the bounded trials. Callers must
// independently authenticate every parent root and the exact schedule first.
fn reconcile_verified_siblings(
    chain_id: &str,
    candidate: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    cadence: &[MonetaryCadenceSegment],
    schedule: &DormantNativeEconomicScheduleV3,
    mut opening: LinearReplayState,
) -> Result<(DormantNativeSiblingFeeTrialV3, LinearReplayState), PulseError> {
    let merge = &envelopes[candidate];
    // Full branch-local replay above has already checked every signature,
    // input and committed parent root. Reconcile only in authenticated order:
    // a missing input may be skipped solely when its accepted spend or its
    // losing ancestor explains the absence. Any other absence fails closed.
    let mut accepted = Vec::new();
    let mut skipped = Vec::new();
    let mut excluded_by_policy = Vec::new();
    let mut consumed = BTreeSet::new();
    let mut losing_txids = BTreeSet::new();
    let mut txids = BTreeSet::new();
    let mut fees_by_block = BTreeMap::new();
    let mut total_fees = 0_u64;
    for position in &schedule.positions {
        let hash = &position.block_hash;
        if !merge.header.parents.contains(hash) {
            continue;
        }
        let Some(score) = position.economic_score else {
            excluded_by_policy.extend(
                envelopes[hash]
                    .transactions
                    .iter()
                    .skip(1)
                    .map(|tx| (hash.clone(), tx.txid.clone())),
            );
            fees_by_block.insert(hash.clone(), 0);
            continue;
        };
        let mut fee = 0_u64;
        for tx in envelopes[hash].transactions.iter().skip(1) {
            if txids.contains(&tx.txid)
                || tx.inputs.iter().any(|input| {
                    consumed.contains(&input.previous_output)
                        || (!opening.state.utxos.contains_key(&input.previous_output)
                            && losing_txids.contains(&input.previous_output.txid))
                })
            {
                losing_txids.insert(tx.txid.clone());
                skipped.push((hash.clone(), tx.txid.clone()));
            } else if is_immature_reward_spend(
                &opening.state,
                &opening.pending,
                tx,
                chain_id,
                score.saturating_sub(1),
                cadence,
            )? {
                remember_skipped(&mut opening.created, tx, true)?;
                losing_txids.insert(tx.txid.clone());
                skipped.push((hash.clone(), tx.txid.clone()));
            } else {
                apply_verified_transfer(
                    &mut opening.state,
                    &mut opening.created,
                    tx,
                    chain_id,
                    envelopes[hash].header.height,
                )?;
                consumed.extend(tx.inputs.iter().map(|input| input.previous_output.clone()));
                txids.insert(tx.txid.clone());
                accepted.push((hash.clone(), tx.txid.clone()));
                fee = fee
                    .checked_add(tx.fee)
                    .ok_or_else(|| invalid("sibling block fee overflow"))?;
                total_fees = total_fees
                    .checked_add(tx.fee)
                    .ok_or_else(|| invalid("sibling trial fee overflow"))?;
            }
        }
        fees_by_block.insert(hash.clone(), fee);
    }

    // Unlike a side-block conflict loser, a transfer included by the merge
    // itself must be valid against the reconciled ordinary state. A spent,
    // excluded or duplicate input fails the entire trial; a signed spend of an
    // immature reward is only skipped. No new reward is materialized until after
    // every merge transfer is verified.
    let mut merge_fees = 0_u64;
    for tx in merge.transactions.iter().skip(1) {
        if !txids.insert(tx.txid.clone()) {
            return Err(invalid("duplicate merge transfer"));
        }
        if is_immature_reward_spend(
            &opening.state,
            &opening.pending,
            tx,
            chain_id,
            schedule.final_economic_score.saturating_sub(1),
            cadence,
        )? {
            remember_skipped(&mut opening.created, tx, false)?;
            skipped.push((candidate.clone(), tx.txid.clone()));
            continue;
        }
        apply_verified_transfer(
            &mut opening.state,
            &mut opening.created,
            tx,
            chain_id,
            merge.header.height,
        )?;
        accepted.push((candidate.clone(), tx.txid.clone()));
        merge_fees = merge_fees
            .checked_add(tx.fee)
            .ok_or_else(|| invalid("merge block fee overflow"))?;
    }
    if merge.transactions.len() > 1 {
        fees_by_block.insert(candidate.clone(), merge_fees);
    }
    total_fees = total_fees
        .checked_add(merge_fees)
        .ok_or_else(|| invalid("sibling and merge fee overflow"))?;

    let remaining_spendable_atoms = opening.state.utxos.values().try_fold(0_u64, |sum, coin| {
        sum.checked_add(coin.amount)
            .ok_or_else(|| invalid("ordinary trial balance overflow"))
    })?;
    if remaining_spendable_atoms.checked_add(total_fees) != Some(opening.report.spendable_atoms) {
        return Err(invalid("ordinary trial spendable value plus fees mismatch"));
    }
    // Derive claims only for eligible positions of the authenticated
    // schedule. Excluded reds have no reward outpoint or economic time.
    let candidate_score = schedule.final_economic_score;
    let mut hypothetical_reward_positions = Vec::new();
    let mut hypothetical_total_issued_atoms = opening.report.total_subsidy_atoms;
    let mut hypothetical_reward_reserve_before_maturity_atoms = opening.report.pending_reward_atoms;
    let mut previous_score = opening.report.monetary_score;
    for position in &schedule.positions {
        let hash = &position.block_hash;
        if hash != candidate && !merge.header.parents.contains(hash) {
            continue;
        }
        let Some(score) = position.economic_score else {
            continue;
        };
        if previous_score.checked_add(1) != Some(score) {
            return Err(invalid("noncontiguous sibling reward plan"));
        }
        previous_score = score;
        let accepted_fees_atoms = if hash == candidate {
            merge_fees
        } else {
            *fees_by_block
                .get(hash)
                .ok_or_else(|| invalid("missing sibling fee attribution"))?
        };
        let claim = &envelopes[hash].transactions[0];
        let outpoint = settlement_outpoint_v3(chain_id, hash, &claim.txid);
        if !opening.created.insert(outpoint.clone()) {
            return Err(invalid("repeated hypothetical reward outpoint"));
        }
        let subsidy_atoms = position.scheduled_subsidy_atoms;
        let claim_atoms = subsidy_atoms
            .checked_add(accepted_fees_atoms)
            .ok_or_else(|| invalid("hypothetical reward overflow"))?;
        hypothetical_total_issued_atoms = hypothetical_total_issued_atoms
            .checked_add(subsidy_atoms)
            .ok_or_else(|| invalid("hypothetical issuance overflow"))?;
        hypothetical_reward_reserve_before_maturity_atoms =
            hypothetical_reward_reserve_before_maturity_atoms
                .checked_add(claim_atoms)
                .ok_or_else(|| invalid("hypothetical reward reserve overflow"))?;
        hypothetical_reward_positions.push(DormantNativeSiblingRewardPositionV3 {
            block_hash: hash.clone(),
            score,
            outpoint,
            beneficiary: claim.outputs[0].address.clone(),
            subsidy_atoms,
            accepted_fees_atoms,
            claim_atoms,
            economic_maturity_at_candidate: economic_maturity_reached(
                score,
                candidate_score,
                cadence,
            )
            .map_err(|e| invalid(e.to_string()))?,
        });
    }
    let scheduled = total_supply_atoms_for_score(candidate_score, cadence)
        .map_err(|e| invalid(e.to_string()))?;
    if previous_score != candidate_score
        || hypothetical_reward_positions.last().map(|p| &p.block_hash) != Some(candidate)
        || hypothetical_total_issued_atoms != scheduled
        || scheduled != schedule.total_scheduled_subsidy_atoms
        || remaining_spendable_atoms.checked_add(hypothetical_reward_reserve_before_maturity_atoms)
            != Some(scheduled)
    {
        return Err(invalid("hypothetical reward plan does not conserve supply"));
    }
    let ordinary_only_state_root = opening.state.compute_state_root_v3()?;
    // Materialize the hypothetical reward queue only AFTER ordinary spends.
    // Preserve the independently replayed prefix's pending claims rather
    // than deriving them from caller-supplied balances or branch-local sums.
    for position in &hypothetical_reward_positions {
        opening.pending.push_back((
            position.score,
            Utxo {
                outpoint: position.outpoint.clone(),
                address: position.beneficiary.clone(),
                amount: position.claim_atoms,
                coinbase: true,
                height: envelopes[&position.block_hash].header.height,
            },
        ));
    }
    let mut hypothetical_newly_matured_rewards = 0;
    while let Some((reward_score, _)) = opening.pending.front() {
        if !economic_maturity_reached(*reward_score, candidate_score, cadence)
            .map_err(|e| invalid(e.to_string()))?
        {
            break;
        }
        let (_, coin) = opening.pending.pop_front().expect("checked nonempty queue");
        if coin.amount != 0 {
            insert_coin(&mut opening.state, coin)?;
        }
        hypothetical_newly_matured_rewards += 1;
    }
    let hypothetical_post_maturity_spendable_atoms =
        opening.state.utxos.values().try_fold(0_u64, |sum, coin| {
            sum.checked_add(coin.amount)
                .ok_or_else(|| invalid("hypothetical mature balance overflow"))
        })?;
    let hypothetical_post_maturity_pending_atoms =
        opening.pending.iter().try_fold(0_u64, |sum, (_, coin)| {
            sum.checked_add(coin.amount)
                .ok_or_else(|| invalid("hypothetical pending balance overflow"))
        })?;
    if hypothetical_post_maturity_spendable_atoms
        .checked_add(hypothetical_post_maturity_pending_atoms)
        != Some(scheduled)
    {
        return Err(invalid("hypothetical post-maturity supply mismatch"));
    }
    let report = DormantNativeSiblingFeeTrialV3 {
        policy: schedule.policy,
        order_digest: schedule.order_digest.clone(),
        accepted,
        skipped,
        excluded_by_policy,
        fees_by_block,
        total_fees,
        opening_state_root: opening.report.state_root,
        ordinary_only_state_root,
        opening_spendable_atoms: opening.report.spendable_atoms,
        remaining_spendable_atoms,
        unchanged_pending_reward_atoms: opening.report.pending_reward_atoms,
        hypothetical_reward_positions,
        hypothetical_total_issued_atoms,
        hypothetical_reward_reserve_before_maturity_atoms,
        hypothetical_post_maturity_state_root: opening.state.compute_state_root_v3()?,
        hypothetical_post_maturity_spendable_atoms,
        hypothetical_post_maturity_pending_atoms,
        hypothetical_newly_matured_rewards,
    };
    opening.report.order_digest = report.order_digest.clone();
    opening.report.state_root = report.hypothetical_post_maturity_state_root.clone();
    opening.report.monetary_score = candidate_score;
    opening.report.total_subsidy_atoms = scheduled;
    opening.report.spendable_atoms = report.hypothetical_post_maturity_spendable_atoms;
    opening.report.pending_reward_atoms = report.hypothetical_post_maturity_pending_atoms;
    opening.report.mature_rewards += report.hypothetical_newly_matured_rewards;
    opening.report.applied_transfers += report.accepted.len();
    Ok((report, opening))
}

/// Convenience wrapper for the two-stage dormant experiment.
pub fn verify_dormant_native_two_sibling_merges(
    chain_id: &str,
    genesis_ns: u64,
    trusted_genesis: &str,
    candidate: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    cadence: &[MonetaryCadenceSegment],
    trial_k: usize,
) -> Result<
    (
        DormantNativeSiblingFeeTrialV3,
        DormantNativeSiblingFeeTrialV3,
    ),
    PulseError,
> {
    let reports = verify_dormant_native_sibling_merge_sequence(
        chain_id,
        genesis_ns,
        trusted_genesis,
        candidate,
        envelopes,
        cadence,
        trial_k,
        2,
    )?;
    let [first, second]: [DormantNativeSiblingFeeTrialV3; 2] = reports
        .try_into()
        .map_err(|_| invalid("incorrect two-stage report count"))?;
    Ok((first, second))
}

/// Maximum number of consecutive sibling diamonds in this offline trial.
/// The existing independent block and transaction budgets also apply.
pub const MAX_DORMANT_SIBLING_MERGE_STAGES: usize = 8;

/// Replay exactly the requested number of consecutive two-parent sibling
/// diamonds under the UNAPPROVED all-position policy. The first diamond
/// follows a linear prefix; each subsequent pair directly descends from the
/// preceding merge. Validate every branch-local root and every merge root,
/// preserving the pending rewards and created-outpoint history. A changed
/// canonical prefix, intervening chain segment, unrelated block or arbitrary
/// nested DAG fails closed. No production monetary or finality authority.
#[allow(clippy::too_many_arguments)]
pub fn verify_dormant_native_sibling_merge_sequence(
    chain_id: &str,
    genesis_ns: u64,
    trusted_genesis: &str,
    candidate: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    cadence: &[MonetaryCadenceSegment],
    trial_k: usize,
    stages: usize,
) -> Result<Vec<DormantNativeSiblingFeeTrialV3>, PulseError> {
    verify_dormant_native_sibling_merge_sequence_with_policy(
        chain_id,
        genesis_ns,
        trusted_genesis,
        candidate,
        envelopes,
        cadence,
        DormantNativeEconomicSchedulePolicyV3 {
            trial_k,
            ordinal_policy: DormantNativeEconomicOrdinalPolicyV3::AllOrderedBlocks,
        },
        stages,
    )
}

/// Compare the two explicitly unapproved economic policies across consecutive
/// diamonds. Each stage must preserve the authenticated prefix schedule,
/// independently validate both branch roots, and bind its own merge root.
/// Red positions excluded by policy contribute no fees, subsidy or maturity.
/// This is a bounded diagnostic, never production monetary authority.
#[allow(clippy::too_many_arguments)]
pub fn verify_dormant_native_sibling_merge_sequence_with_policy(
    chain_id: &str,
    genesis_ns: u64,
    trusted_genesis: &str,
    candidate: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    cadence: &[MonetaryCadenceSegment],
    policy: DormantNativeEconomicSchedulePolicyV3,
    stages: usize,
) -> Result<Vec<DormantNativeSiblingFeeTrialV3>, PulseError> {
    replay_dormant_sibling_merge_sequence(
        chain_id,
        genesis_ns,
        trusted_genesis,
        candidate,
        envelopes,
        cadence,
        policy,
        stages,
        false,
        false,
        2,
    )
    .map(|(reports, _)| reports)
}

/// Bounded experimental sibling diamonds separated by zero or more
/// authenticated single-parent blocks. Every intervening block must preserve
/// the exact prior economic schedule and independently match its UTXO root.
/// The candidate must still end in a diamond, and the same global corpus
/// and stage limits apply. No arbitrary interleaved DAG or live authority.
#[allow(clippy::too_many_arguments)]
pub fn verify_dormant_native_sibling_merges_with_linear_bridges(
    chain_id: &str,
    genesis_ns: u64,
    trusted_genesis: &str,
    candidate: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    cadence: &[MonetaryCadenceSegment],
    policy: DormantNativeEconomicSchedulePolicyV3,
    stages: usize,
) -> Result<Vec<DormantNativeSiblingFeeTrialV3>, PulseError> {
    replay_dormant_sibling_merge_sequence(
        chain_id,
        genesis_ns,
        trusted_genesis,
        candidate,
        envelopes,
        cadence,
        policy,
        stages,
        true,
        false,
        2,
    )
    .map(|(reports, _)| reports)
}

/// Derive a complete, policy-bound monetary state commitment from a fully
/// verified bounded sibling/bridge replay (2..=8 siblings per stage), optionally
/// followed by a linear continuation after the final merge. This is diagnostic evidence only,
/// not a signed checkpoint, approved finality or persistence authority.
/// The digest binds the network, tip, ordered state, pending rewards and
/// created outpoint history using the existing canonical state encoding,
/// plus the explicit experimental schedule identity in a distinct domain.
#[allow(clippy::too_many_arguments)]
pub fn inspect_dormant_native_sibling_sequence_monetary_commitment(
    chain_id: &str,
    genesis_ns: u64,
    trusted_genesis: &str,
    candidate: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    cadence: &[MonetaryCadenceSegment],
    policy: DormantNativeEconomicSchedulePolicyV3,
    stages: usize,
) -> Result<String, PulseError> {
    let (_, replay) = replay_dormant_sibling_merge_sequence(
        chain_id,
        genesis_ns,
        trusted_genesis,
        candidate,
        envelopes,
        cadence,
        policy,
        stages,
        true,
        true,
        MAX_TRIAL_MERGE_PARENTS,
    )?;
    let state_digest =
        linear_checkpoint_commitment(chain_id, genesis_ns, trusted_genesis, candidate, &replay);
    let schedule_digest = dormant_economic_schedule_fingerprint(policy, cadence)?;
    Ok(admission_commitment(&state_digest, &schedule_digest, true))
}

fn admission_commitment(state_digest: &str, schedule_digest: &str, merged: bool) -> String {
    use sha2::{Digest, Sha256};

    let mut hash = Sha256::new();
    if merged {
        hash.update(b"PulseDAG:UNAPPROVED:bounded-sibling-monetary:v1");
    } else {
        hash.update(b"PulseDAG:UNAPPROVED:bounded-linear-admission:v1");
    }
    // Both inner commitments are fixed-width lowercase SHA-256 hex strings.
    hash.update(state_digest.as_bytes());
    hash.update(schedule_digest.as_bytes());
    hex::encode(hash.finalize())
}

/// Reconstructed evidence, never an accepted-block capability or a writer token.
/// The bounded classical regression verifier is not hybrid public authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DormantNativeAdmissionReportV3 {
    pub candidate_hash: BlockId,
    pub merge_stages: usize,
    pub schedule_policy_fingerprint: String,
    pub monetary_commitment: String,
    pub monetary: DormantNativeLinearMonetaryReportV3,
}

/// Derive the supported replay shape from authenticated selected ancestry,
/// rather than accepting a caller-supplied number of merge stages. Both a
/// genesis/linear prefix and bounded sibling stages must pass expected-target
/// verification and monetary replay. Unsupported DAG shapes still fail closed.
pub fn inspect_dormant_native_candidate_admission_report(
    chain_id: &str,
    genesis_ns: u64,
    trusted_genesis: &str,
    candidate: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    cadence: &[MonetaryCadenceSegment],
    policy: DormantNativeEconomicSchedulePolicyV3,
) -> Result<DormantNativeAdmissionReportV3, PulseError> {
    if envelopes.is_empty()
        || envelopes.len() > MAX_TRIAL_BLOCKS
        || cadence.len() > MAX_TRIAL_CADENCE_SEGMENTS
    {
        return Err(invalid("combined admission report budget exceeded"));
    }
    let mut headers = BTreeMap::new();
    for (hash, envelope) in envelopes {
        if hash != &envelope.hash {
            return Err(invalid("incorrect combined admission envelope map key"));
        }
        headers.insert(hash.clone(), envelope.header.clone());
    }
    let evaluation =
        crate::retarget_genesis_guard_v3::verify_dormant_native_full_dag_retarget_v3_ns(
            chain_id,
            genesis_ns,
            trusted_genesis,
            std::slice::from_ref(candidate),
            &headers,
            policy.trial_k,
        )?;
    let mut stages = 0usize;
    let mut current = candidate.as_str();
    let mut seen = BTreeSet::new();
    loop {
        if !seen.insert(current) || seen.len() > headers.len() {
            return Err(invalid("invalid admission selected ancestry"));
        }
        let header = headers
            .get(current)
            .ok_or_else(|| invalid("missing admission header"))?;
        let metadata = evaluation
            .blocks
            .get(current)
            .ok_or_else(|| invalid("missing admission metadata"))?;
        if current == trusted_genesis {
            if metadata.selected_parent.is_some() {
                return Err(invalid("unexpected genesis selected parent"));
            }
            break;
        }
        if header.parents.len() > 1 {
            stages += 1;
            if stages > MAX_DORMANT_SIBLING_MERGE_STAGES {
                return Err(invalid("admission merge stage budget exceeded"));
            }
        }
        current = metadata
            .selected_parent
            .as_deref()
            .ok_or_else(|| invalid("admission ancestry does not reach genesis"))?;
    }
    let replay = if stages == 0 {
        replay_linear_state(
            chain_id,
            genesis_ns,
            trusted_genesis,
            candidate,
            envelopes,
            cadence,
        )?
    } else {
        replay_dormant_sibling_merge_sequence(
            chain_id,
            genesis_ns,
            trusted_genesis,
            candidate,
            envelopes,
            cadence,
            policy,
            stages,
            true,
            true,
            MAX_TRIAL_MERGE_PARENTS,
        )?
        .1
    };
    let state_digest =
        linear_checkpoint_commitment(chain_id, genesis_ns, trusted_genesis, candidate, &replay);
    let schedule_policy_fingerprint = dormant_economic_schedule_fingerprint(policy, cadence)?;
    let monetary_commitment =
        admission_commitment(&state_digest, &schedule_policy_fingerprint, stages != 0);
    Ok(DormantNativeAdmissionReportV3 {
        candidate_hash: candidate.clone(),
        merge_stages: stages,
        schedule_policy_fingerprint,
        monetary_commitment,
        monetary: replay.report,
    })
}

/// Combined offline admission precheck over one exact retained corpus.
/// The caller supplies the externally pinned network and explicit trial
/// policy. Check every expected PoW target before returning a monetary
/// commitment; a valid UTXO root alone is insufficient. The returned
/// digest is the existing monetary commitment, NOT an activation token,
/// approved protocol identity, finality or persistence authorization.
#[allow(clippy::too_many_arguments)]
pub fn verify_dormant_native_retarget_monetary_commitment(
    chain_id: &str,
    genesis_ns: u64,
    trusted_genesis: &str,
    candidate: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    cadence: &[MonetaryCadenceSegment],
    policy: DormantNativeEconomicSchedulePolicyV3,
    stages: usize,
) -> Result<String, PulseError> {
    if envelopes.is_empty()
        || envelopes.len() > MAX_TRIAL_BLOCKS
        || cadence.len() > MAX_TRIAL_CADENCE_SEGMENTS
        || !(1..=MAX_DORMANT_SIBLING_MERGE_STAGES).contains(&stages)
    {
        return Err(invalid("combined admission trial budget exceeded"));
    }
    let mut headers = BTreeMap::new();
    for (hash, envelope) in envelopes {
        if hash != &envelope.hash {
            return Err(invalid("incorrect combined admission envelope map key"));
        }
        headers.insert(hash.clone(), envelope.header.clone());
    }
    crate::retarget_genesis_guard_v3::verify_dormant_native_full_dag_retarget_v3_ns(
        chain_id,
        genesis_ns,
        trusted_genesis,
        std::slice::from_ref(candidate),
        &headers,
        policy.trial_k,
    )?;
    inspect_dormant_native_sibling_sequence_monetary_commitment(
        chain_id,
        genesis_ns,
        trusted_genesis,
        candidate,
        envelopes,
        cadence,
        policy,
        stages,
    )
}

#[allow(clippy::too_many_arguments)]
fn replay_dormant_sibling_merge_sequence(
    chain_id: &str,
    genesis_ns: u64,
    trusted_genesis: &str,
    candidate: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    cadence: &[MonetaryCadenceSegment],
    policy: DormantNativeEconomicSchedulePolicyV3,
    stages: usize,
    allow_linear_bridges: bool,
    allow_terminal_linear: bool,
    max_siblings: usize,
) -> Result<(Vec<DormantNativeSiblingFeeTrialV3>, LinearReplayState), PulseError> {
    if !(1..=MAX_DORMANT_SIBLING_MERGE_STAGES).contains(&stages)
        || envelopes.len() > MAX_TRIAL_BLOCKS
        || cadence.len() > MAX_TRIAL_CADENCE_SEGMENTS
    {
        return Err(invalid("nested sibling trial budget exceeded"));
    }
    let mut items = 0usize;
    for (hash, envelope) in envelopes {
        if hash != &envelope.hash {
            return Err(invalid("incorrect nested envelope map key"));
        }
        validate_dormant_native_v3_monetary_body_preflight(envelope, chain_id)?;
        for tx in envelope.transactions.iter().skip(1) {
            items = items
                .checked_add(1)
                .and_then(|n| n.checked_add(tx.inputs.len()))
                .and_then(|n| n.checked_add(tx.outputs.len()))
                .ok_or_else(|| invalid("nested transaction budget overflow"))?;
            if items > MAX_TRIAL_ORDINARY_ITEMS {
                return Err(invalid("nested transaction budget exceeded"));
            }
        }
    }
    // Peel the exact sibling set and merge in each later stage. Removing owned map
    // entries also rejects a repeated block/cycle before replay.
    let mut prefix = envelopes.clone();
    let mut first = candidate.clone();
    let mut terminal = Vec::new();
    if allow_terminal_linear {
        loop {
            let body = prefix
                .get(&first)
                .ok_or_else(|| invalid("missing terminal linear ancestor"))?;
            if body.header.parents.len() != 1 {
                break;
            }
            let block = prefix
                .remove(&first)
                .ok_or_else(|| invalid("missing terminal linear block"))?;
            first = block.header.parents[0].clone();
            terminal.push(block);
        }
    }
    let mut later = Vec::with_capacity(stages - 1);
    for _ in 1..stages {
        let merge = prefix
            .remove(&first)
            .ok_or_else(|| invalid("missing nested merge"))?;
        if !(2..=max_siblings).contains(&merge.header.parents.len()) {
            return Err(invalid("nested merge sibling count exceeds trial shape"));
        }
        let mut siblings = Vec::with_capacity(merge.header.parents.len());
        for hash in &merge.header.parents {
            let sibling = prefix
                .remove(hash)
                .ok_or_else(|| invalid("missing nested merge parent"))?;
            if sibling.header.parents.len() != 1 {
                return Err(invalid("unsupported nested sibling ancestry"));
            }
            siblings.push(sibling);
        }
        if siblings
            .iter()
            .skip(1)
            .any(|sibling| sibling.header.parents != siblings[0].header.parents)
        {
            return Err(invalid("nested siblings must share the preceding merge"));
        }
        first = siblings[0].header.parents[0].clone();
        let mut bridges = Vec::new();
        if allow_linear_bridges {
            // Peel only the unique linear path between adjacent diamonds.
            // Removing entries bounds this walk by the same full corpus.
            loop {
                let body = prefix
                    .get(&first)
                    .ok_or_else(|| invalid("missing linear bridge ancestor"))?;
                if body.header.parents.len() != 1 {
                    break;
                }
                let bridge = prefix
                    .remove(&first)
                    .ok_or_else(|| invalid("missing linear bridge"))?;
                first = bridge.header.parents[0].clone();
                bridges.push(bridge);
            }
        }
        later.push((merge, siblings, bridges));
    }
    if !prefix
        .get(&first)
        .is_some_and(|body| (2..=max_siblings).contains(&body.header.parents.len()))
    {
        return Err(invalid("first merge sibling count exceeds trial shape"));
    }
    let (first_report, mut opening) = replay_dormant_sibling_fee_trial(
        chain_id,
        genesis_ns,
        trusted_genesis,
        &first,
        &prefix,
        cadence,
        policy,
    )?;
    if opening.report.state_root != prefix[&first].header.state_root {
        return Err(invalid("first merge state root mismatch"));
    }
    let headers = prefix
        .iter()
        .map(|(hash, body)| (hash.clone(), body.header.clone()))
        .collect();
    let mut previous_schedule = inspect_dormant_native_economic_schedule(
        chain_id,
        genesis_ns,
        trusted_genesis,
        &first,
        &headers,
        cadence,
        policy,
    )?;
    let mut reports = vec![first_report];
    for (merge, siblings, bridges) in later.into_iter().rev() {
        for bridge in bridges.into_iter().rev() {
            append_verified_sibling_linear_block(
                chain_id,
                genesis_ns,
                trusted_genesis,
                &mut prefix,
                cadence,
                policy,
                &mut opening,
                &mut previous_schedule,
                bridge,
            )?;
        }
        let previous_len = prefix.len();
        let sibling_count = siblings.len();
        for sibling in siblings {
            let mut branch = opening.clone();
            let next = branch
                .report
                .monetary_score
                .checked_add(1)
                .ok_or_else(|| invalid("nested branch score overflow"))?;
            apply_linear_trial_block(&mut branch, chain_id, &sibling, next, cadence)?;
            if prefix.insert(sibling.hash.clone(), sibling).is_some() {
                return Err(invalid("repeated nested sibling"));
            }
        }
        let hash = merge.hash.clone();
        let committed_root = merge.header.state_root.clone();
        if prefix.insert(hash.clone(), merge).is_some() {
            return Err(invalid("repeated nested merge"));
        }
        let headers = prefix
            .iter()
            .map(|(hash, body)| (hash.clone(), body.header.clone()))
            .collect();
        let schedule = inspect_dormant_native_economic_schedule(
            chain_id,
            genesis_ns,
            trusted_genesis,
            &hash,
            &headers,
            cadence,
            policy,
        )?;
        if schedule.positions.get(..previous_len) != Some(previous_schedule.positions.as_slice())
            || schedule.positions.last().map(|p| &p.block_hash) != Some(&hash)
            || schedule.positions.len() != previous_len + sibling_count + 1
        {
            return Err(invalid("nested merge changes verified prefix order"));
        }
        let (report, state) =
            reconcile_verified_siblings(chain_id, &hash, &prefix, cadence, &schedule, opening)?;
        if report.hypothetical_post_maturity_state_root != committed_root {
            return Err(invalid(if reports.len() == 1 {
                "second merge state root mismatch"
            } else {
                "later merge state root mismatch"
            }));
        }
        reports.push(report);
        opening = state;
        previous_schedule = schedule;
    }
    for block in terminal.into_iter().rev() {
        append_verified_sibling_linear_block(
            chain_id,
            genesis_ns,
            trusted_genesis,
            &mut prefix,
            cadence,
            policy,
            &mut opening,
            &mut previous_schedule,
            block,
        )?;
    }
    Ok((reports, opening))
}

#[allow(clippy::too_many_arguments)]
fn append_verified_sibling_linear_block(
    chain_id: &str,
    genesis_ns: u64,
    trusted_genesis: &str,
    prefix: &mut BTreeMap<BlockId, BlockEnvelopeV3>,
    cadence: &[MonetaryCadenceSegment],
    policy: DormantNativeEconomicSchedulePolicyV3,
    opening: &mut LinearReplayState,
    previous_schedule: &mut DormantNativeEconomicScheduleV3,
    bridge: BlockEnvelopeV3,
) -> Result<(), PulseError> {
    let previous_len = prefix.len();
    let hash = bridge.hash.clone();
    if prefix.insert(hash.clone(), bridge).is_some() {
        return Err(invalid("repeated linear bridge"));
    }
    let headers = prefix
        .iter()
        .map(|(hash, body)| (hash.clone(), body.header.clone()))
        .collect();
    let schedule = inspect_dormant_native_economic_schedule(
        chain_id,
        genesis_ns,
        trusted_genesis,
        &hash,
        &headers,
        cadence,
        policy,
    )?;
    let next = opening
        .report
        .monetary_score
        .checked_add(1)
        .ok_or_else(|| invalid("linear bridge score overflow"))?;
    if schedule.positions.get(..previous_len) != Some(previous_schedule.positions.as_slice())
        || schedule.positions.len() != previous_len + 1
        || schedule.positions.last().map(|p| &p.block_hash) != Some(&hash)
        || schedule.final_economic_score != next
    {
        return Err(invalid("linear bridge changes verified prefix order"));
    }
    apply_linear_trial_block(opening, chain_id, &prefix[&hash], next, cadence)?;
    opening.report.order_digest = schedule.order_digest.clone();
    *previous_schedule = schedule;
    Ok(())
}

/// Explicit, unapproved alternatives for the mapping from authenticated DAG
/// order to monetary time. Neither may be inferred from block height or a
/// caller-supplied color map. Selection requires a separate protocol freeze.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DormantNativeEconomicOrdinalPolicyV3 {
    AllOrderedBlocks,
    SelectedAndBlueOnly,
}

/// Explicitly pair trial topology and economic policy; neither is a default
/// or an approved network constant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DormantNativeEconomicSchedulePolicyV3 {
    pub trial_k: usize,
    pub ordinal_policy: DormantNativeEconomicOrdinalPolicyV3,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DormantNativeEconomicPositionV3 {
    pub block_hash: BlockId,
    pub economic_score: Option<u64>,
    pub scheduled_subsidy_atoms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DormantNativeEconomicScheduleV3 {
    pub policy: DormantNativeEconomicOrdinalPolicyV3,
    /// Diagnostic identity only; not a consensus or finality fingerprint.
    pub schedule_policy_fingerprint: String,
    pub order_digest: String,
    pub cadence_fingerprint: String,
    pub positions: Vec<DormantNativeEconomicPositionV3>,
    pub final_economic_score: u64,
    pub total_scheduled_subsidy_atoms: u64,
}

/// Bind the experimental ordinal rule and K to the complete monetary curve
/// and cadence. Fixed-width encoding: domain, 32-byte curve hash, 32-byte
/// cadence hash, little-endian u64 K, one-byte ordinal tag (0 or 1).
/// This does not bind network identity, fee settlement or finality.
fn dormant_economic_schedule_fingerprint(
    policy: DormantNativeEconomicSchedulePolicyV3,
    cadence: &[MonetaryCadenceSegment],
) -> Result<String, PulseError> {
    use crate::monetary_v3::{canonical_monetary_cadence_bytes_v3, MONETARY_POLICY_CANONICAL_V3};
    use sha2::{Digest, Sha256};

    let k = u64::try_from(policy.trial_k).map_err(|_| invalid("trial K width overflow"))?;
    let tag = match policy.ordinal_policy {
        DormantNativeEconomicOrdinalPolicyV3::AllOrderedBlocks => 0_u8,
        DormantNativeEconomicOrdinalPolicyV3::SelectedAndBlueOnly => 1_u8,
    };
    let cadence_bytes =
        canonical_monetary_cadence_bytes_v3(cadence).map_err(|e| invalid(e.to_string()))?;
    let mut hash = Sha256::new();
    hash.update(b"PulseDAG:UNAPPROVED:GD08:economic-schedule:v1");
    hash.update(Sha256::digest(MONETARY_POLICY_CANONICAL_V3));
    hash.update(Sha256::digest(cadence_bytes));
    hash.update(k.to_le_bytes());
    hash.update([tag]);
    Ok(hex::encode(hash.finalize()))
}

/// Derive both possible economic schedules from actual authenticated native
/// GHOSTDAG ancestry. A red block excluded from monetary time has no ordinal
/// or subsidy under the second alternative. This is schedule arithmetic only:
/// no fee eligibility, signed replay, finality, header-root or admission proof.
pub fn inspect_dormant_native_economic_schedule(
    chain_id: &str,
    genesis_ns: u64,
    trusted_genesis: &str,
    candidate: &BlockId,
    headers: &BTreeMap<BlockId, crate::header_v3::BlockHeaderV3>,
    cadence: &[MonetaryCadenceSegment],
    schedule_policy: DormantNativeEconomicSchedulePolicyV3,
) -> Result<DormantNativeEconomicScheduleV3, PulseError> {
    use crate::native_gd08_order_kernel_v3::DormantGd08Role;

    let DormantNativeEconomicSchedulePolicyV3 {
        trial_k,
        ordinal_policy: policy,
    } = schedule_policy;

    if headers.is_empty()
        || headers.len() > MAX_TRIAL_BLOCKS
        || cadence.len() > MAX_TRIAL_CADENCE_SEGMENTS
    {
        return Err(invalid("economic schedule diagnostic budget exceeded"));
    }
    let cadence_fingerprint =
        monetary_cadence_fingerprint_v3(cadence).map_err(|e| invalid(e.to_string()))?;
    let order = derive_dormant_native_gd08_order_from_ghostdag_trial(
        chain_id,
        genesis_ns,
        trusted_genesis,
        candidate,
        headers,
        trial_k,
    )?;
    if order.ordered.len() != headers.len() {
        return Err(invalid("economic schedule requires exact reachable corpus"));
    }
    let mut positions = Vec::with_capacity(order.ordered.len());
    let mut score = 0_u64;
    let mut issued = 0_u64;
    for hash in &order.ordered {
        let slot = order
            .slots
            .get(hash)
            .ok_or_else(|| invalid("missing authenticated economic role"))?;
        let (economic_score, subsidy) = if hash == trusted_genesis {
            (Some(0), 0)
        } else if policy == DormantNativeEconomicOrdinalPolicyV3::SelectedAndBlueOnly
            && slot.role == DormantGd08Role::MergeRed
        {
            (None, 0)
        } else {
            score = score
                .checked_add(1)
                .ok_or_else(|| invalid("economic ordinal overflow"))?;
            let subsidy =
                subsidy_atoms_for_score(score, cadence).map_err(|e| invalid(e.to_string()))?;
            (Some(score), subsidy)
        };
        issued = issued
            .checked_add(subsidy)
            .ok_or_else(|| invalid("scheduled issuance overflow"))?;
        positions.push(DormantNativeEconomicPositionV3 {
            block_hash: hash.clone(),
            economic_score,
            scheduled_subsidy_atoms: subsidy,
        });
    }
    if issued != total_supply_atoms_for_score(score, cadence).map_err(|e| invalid(e.to_string()))? {
        return Err(invalid(
            "economic schedule does not match cumulative supply",
        ));
    }
    Ok(DormantNativeEconomicScheduleV3 {
        policy,
        schedule_policy_fingerprint: dormant_economic_schedule_fingerprint(
            schedule_policy,
            cadence,
        )?,
        order_digest: order.digest,
        cadence_fingerprint,
        positions,
        final_economic_score: score,
        total_scheduled_subsidy_atoms: issued,
    })
}

/// Verify the merge header's state commitment under the restricted,
/// all-position sibling trial. This does not approve the color, reward or
/// finality policy, and must not be used for live monetary admission.
pub fn verify_dormant_native_sibling_merge_root(
    chain_id: &str,
    genesis_ns: u64,
    trusted_genesis: &str,
    candidate: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    cadence: &[MonetaryCadenceSegment],
    trial_k: usize,
) -> Result<DormantNativeSiblingFeeTrialV3, PulseError> {
    verify_dormant_native_sibling_merge_root_with_policy(
        chain_id,
        genesis_ns,
        trusted_genesis,
        candidate,
        envelopes,
        cadence,
        DormantNativeEconomicSchedulePolicyV3 {
            trial_k,
            ordinal_policy: DormantNativeEconomicOrdinalPolicyV3::AllOrderedBlocks,
        },
    )
}

/// Bind the candidate header to the independently replayed root under an
/// explicit dormant economic policy. A root from a different policy is not
/// accepted unless the resulting state commitment is identical. This is
/// restricted sibling evidence, not a production admission authority.
pub fn verify_dormant_native_sibling_merge_root_with_policy(
    chain_id: &str,
    genesis_ns: u64,
    trusted_genesis: &str,
    candidate: &BlockId,
    envelopes: &BTreeMap<BlockId, BlockEnvelopeV3>,
    cadence: &[MonetaryCadenceSegment],
    policy: DormantNativeEconomicSchedulePolicyV3,
) -> Result<DormantNativeSiblingFeeTrialV3, PulseError> {
    let report = inspect_dormant_native_sibling_fee_trial_with_policy(
        chain_id,
        genesis_ns,
        trusted_genesis,
        candidate,
        envelopes,
        cadence,
        policy,
    )?;
    let merge = envelopes
        .get(candidate)
        .ok_or_else(|| invalid("missing sibling merge candidate"))?;
    if merge.header.state_root != report.hypothetical_post_maturity_state_root {
        return Err(invalid("sibling trial merge state root mismatch"));
    }
    Ok(report)
}

/// Verify the exact retained linear header prefix before reading snapshot
/// bytes. The checkpoint and selected tip must coincide, and the entire
/// prefix back to independently pinned genesis is required. This is a
/// bounded dormant composition, not multiparent finality or restore authority.
/// Header validation is bounded; signature and byte verification remain in
/// the existing isolated reader, which verifies the signature before I/O.
pub fn read_dormant_verified_linear_checkpoint_prefix_bytes<R: Read>(
    claim: &NativeV3CheckpointSignedClaim,
    pin: &NativeV3ExternallyTrustedCheckpointPin,
    previous: Option<NativeV3PreviousAuthenticatedPosition>,
    frozen_genesis_timestamp_ns: u64,
    headers: &BTreeMap<BlockId, BlockHeaderV3>,
    snapshot: R,
    max_bytes: u64,
) -> Result<DormantVerifiedCheckpointBytes, PulseError> {
    if claim.checkpoint_hash != claim.selected_tip_hash {
        return Err(invalid("linear checkpoint must equal selected tip"));
    }
    verify_retained_linear_checkpoint_headers(
        &pin.chain_id,
        pin.genesis_hash,
        pin.checkpoint_hash,
        (claim.checkpoint_height, claim.blue_score),
        pin.consensus_digest,
        frozen_genesis_timestamp_ns,
        headers,
    )?;
    read_dormant_verified_checkpoint_bytes(claim, pin, previous, snapshot, max_bytes)
}

/// Hybrid-only counterpart: exact retained ancestry, both pinned signatures
/// and immutable snapshot bytes. No classical fallback or restore authority.
pub fn read_dormant_verified_hybrid_linear_checkpoint_prefix_bytes<R: Read>(
    claim: &crate::native_v3_checkpoint_external_signature::NativeV3HybridCheckpointClaim,
    pin: &crate::native_v3_checkpoint_external_signature::NativeV3ExternallyTrustedHybridCheckpointPin,
    previous: Option<NativeV3PreviousAuthenticatedPosition>,
    frozen_genesis_timestamp_ns: u64,
    headers: &BTreeMap<BlockId, BlockHeaderV3>,
    snapshot: R,
    max_bytes: u64,
) -> Result<DormantVerifiedHybridCheckpointBytes, PulseError> {
    let payload = &pin.expected_payload;
    if payload.checkpoint_hash != payload.selected_tip_hash {
        return Err(invalid("linear checkpoint must equal selected tip"));
    }
    verify_retained_linear_checkpoint_headers(
        &payload.chain_id,
        payload.genesis_hash,
        payload.checkpoint_hash,
        (payload.position.height, payload.position.blue_score),
        payload.consensus_digest,
        frozen_genesis_timestamp_ns,
        headers,
    )?;
    crate::native_v3_checkpoint_snapshot_bytes_trial::read_dormant_verified_hybrid_checkpoint_bytes(
        claim, pin, previous, snapshot, max_bytes,
    )
}

fn verify_retained_linear_checkpoint_headers(
    chain_id: &str,
    genesis_hash: [u8; 32],
    checkpoint_hash: [u8; 32],
    position: (u64, u64),
    consensus_digest: [u8; 32],
    frozen_genesis_timestamp_ns: u64,
    headers: &BTreeMap<BlockId, BlockHeaderV3>,
) -> Result<(), PulseError> {
    if headers.is_empty() || headers.len() > MAX_TRIAL_BLOCKS {
        return Err(invalid("invalid bounded retained header prefix length"));
    }
    let genesis = hex::encode(genesis_hash);
    let tip = hex::encode(checkpoint_hash);
    let header = headers
        .get(&tip)
        .ok_or_else(|| invalid("missing retained checkpoint header"))?;
    if (header.height, header.blue_score) != position {
        return Err(invalid(
            "signed position differs from retained checkpoint header",
        ));
    }
    let order = derive_dormant_native_gd08_order_from_ghostdag_trial(
        chain_id,
        frozen_genesis_timestamp_ns,
        &genesis,
        &tip,
        headers,
        0,
    )?;
    if order.ordered.len() != headers.len()
        || order.ordered.first() != Some(&genesis)
        || order.ordered.last() != Some(&tip)
        || order.digest != hex::encode(consensus_digest)
    {
        return Err(invalid("retained prefix differs from pinned linear order"));
    }
    for pair in order.ordered.windows(2) {
        let child = headers
            .get(&pair[1])
            .ok_or_else(|| invalid("missing retained child header"))?;
        if child.parents.as_slice() != &pair[..1] {
            return Err(invalid("nonlinear retained checkpoint prefix"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        block_envelope_v3::build_block_envelope_v3,
        genesis_v3::dormant_native_genesis_envelope_v3_ns,
        header_v3::BlockHeaderV3,
        pow_v3::evaluate_v3_header_pow,
        protocol::BLOCK_HEADER_VERSION_V3,
        reward_settlement_v3::build_reward_claim_transaction_v3,
        tx::{
            address_from_public_key, compute_txid_v2, signing_message_v2, TRANSACTION_VERSION_V2,
        },
        types::{compute_merkle_root, Transaction, TxInput, TxOutput},
    };
    use ed25519_dalek::{Signer, SigningKey};

    const CHAIN: &str = "native-linear-monetary-test-only";
    const NS: u64 = 1_800_000_000_500_000_000;
    const CADENCE: [MonetaryCadenceSegment; 1] = [MonetaryCadenceSegment {
        activation_score: 0,
        target_interval_ns: 3_600_000_000_000,
    }];

    fn mine(
        parent: &str,
        height: u64,
        beneficiary: &str,
        root: String,
        spends: Vec<Transaction>,
    ) -> BlockEnvelopeV3 {
        mine_with_parents(vec![parent.to_owned()], height, beneficiary, root, spends)
    }

    fn mine_with_parents(
        mut parents: Vec<BlockId>,
        height: u64,
        beneficiary: &str,
        root: String,
        spends: Vec<Transaction>,
    ) -> BlockEnvelopeV3 {
        parents.sort();
        let mut transactions =
            vec![build_reward_claim_transaction_v3(beneficiary, height, CHAIN).unwrap()];
        transactions.extend(spends);
        let mut header = BlockHeaderV3 {
            version: BLOCK_HEADER_VERSION_V3,
            parents,
            timestamp_ns: NS + height * 500_000_000,
            difficulty: 0x207f_ffff,
            nonce: 0,
            merkle_root: compute_merkle_root(&transactions),
            state_root: root,
            blue_score: height,
            height,
        };
        header.nonce = (0..4096)
            .find(|nonce| {
                header.nonce = *nonce;
                evaluate_v3_header_pow(&header, CHAIN).unwrap().pow.accepted
            })
            .unwrap();
        build_block_envelope_v3(CHAIN, header, transactions).unwrap()
    }

    fn signed_spend(key: &SigningKey, reward: &OutPoint, amount: u64) -> Transaction {
        let mut tx = Transaction {
            txid: String::new(),
            version: TRANSACTION_VERSION_V2,
            inputs: vec![TxInput {
                previous_output: reward.clone(),
                public_key: hex::encode(key.verifying_key().to_bytes()),
                signature: String::new(),
            }],
            outputs: vec![TxOutput {
                address: "pulse1recipient".into(),
                amount: amount - 1,
            }],
            fee: 1,
            nonce: 3,
        };
        tx.inputs[0].signature = hex::encode(
            key.sign(&signing_message_v2(&tx, CHAIN).unwrap())
                .to_bytes(),
        );
        tx.txid = compute_txid_v2(&tx, CHAIN).unwrap();
        tx
    }

    fn reward(block: &BlockEnvelopeV3, amount: u64) -> Utxo {
        let claim = &block.transactions[0];
        Utxo {
            outpoint: settlement_outpoint_v3(CHAIN, &block.hash, &claim.txid),
            address: claim.outputs[0].address.clone(),
            amount,
            coinbase: true,
            height: block.header.height,
        }
    }

    #[test]
    fn dormant_economic_schedule_identity_binds_policy_k_and_cadence() {
        let genesis = dormant_native_genesis_envelope_v3_ns(CHAIN, NS).unwrap();
        let g = genesis.hash.clone();
        let headers = BTreeMap::from([(g.clone(), genesis.header)]);
        let cadence = crate::monetary_v3::PRODUCTION_CADENCE_V3;
        let inspect = |trial_k, ordinal_policy, cadence: &[MonetaryCadenceSegment]| {
            inspect_dormant_native_economic_schedule(
                CHAIN,
                NS,
                &g,
                &g,
                &headers,
                cadence,
                DormantNativeEconomicSchedulePolicyV3 {
                    trial_k,
                    ordinal_policy,
                },
            )
            .unwrap()
        };
        let all = DormantNativeEconomicOrdinalPolicyV3::AllOrderedBlocks;
        let blue = DormantNativeEconomicOrdinalPolicyV3::SelectedAndBlueOnly;
        let first = inspect(0, all, &cadence);
        let second = inspect(0, blue, &cadence);
        assert_eq!(first.positions, second.positions);
        assert_eq!(first.order_digest, second.order_digest);
        assert_eq!(
            first.schedule_policy_fingerprint,
            "f13bf2e1899e9971bc7f81293276e38c90c68041711a59bf175f566aae16b412"
        );
        assert_eq!(
            second.schedule_policy_fingerprint,
            "c439e6910a2296d6b19cdb26029306910db5bcc474eb0ff26f87bfca341e458d"
        );
        assert_ne!(
            second.schedule_policy_fingerprint,
            inspect(1, blue, &cadence).schedule_policy_fingerprint
        );
        let mut changed = cadence;
        changed[0].target_interval_ns += 1;
        assert_ne!(
            second.schedule_policy_fingerprint,
            inspect(0, blue, &changed).schedule_policy_fingerprint
        );
    }

    // Schedule-only PoW-valid header corpus, not signed UTXO replay.
    // K=0 makes every non-selected sibling red. Widening the same
    // two-height DAG exposes the difference in economic-time semantics.
    #[test]
    fn red_width_changes_all_position_issuance_not_selected_blue_at_500ms() {
        let genesis = dormant_native_genesis_envelope_v3_ns(CHAIN, NS).unwrap();
        let g = genesis.hash.clone();
        let cadence = [MonetaryCadenceSegment {
            activation_score: 0,
            target_interval_ns: 500_000_000,
        }];
        for width in [2_u8, 4, 8] {
            let mut headers = BTreeMap::from([(g.clone(), genesis.header.clone())]);
            let mut parents = Vec::new();
            for index in 0..width {
                let sibling = mine(
                    &g,
                    1,
                    "pulse1miner",
                    format!("{index:02x}").repeat(32),
                    vec![],
                );
                parents.push(sibling.hash.clone());
                headers.insert(sibling.hash, sibling.header);
            }
            let join = mine_with_parents(parents, 2, "pulse1miner", "ef".repeat(32), vec![]);
            headers.insert(join.hash.clone(), join.header);
            let inspect = |ordinal_policy| {
                inspect_dormant_native_economic_schedule(
                    CHAIN,
                    NS,
                    &g,
                    &join.hash,
                    &headers,
                    &cadence,
                    DormantNativeEconomicSchedulePolicyV3 {
                        trial_k: 0,
                        ordinal_policy,
                    },
                )
                .unwrap()
            };
            let all = inspect(DormantNativeEconomicOrdinalPolicyV3::AllOrderedBlocks);
            let blue = inspect(DormantNativeEconomicOrdinalPolicyV3::SelectedAndBlueOnly);
            assert_eq!(all.order_digest, blue.order_digest);
            assert_eq!(all.cadence_fingerprint, blue.cadence_fingerprint);
            assert_eq!(
                all.schedule_policy_fingerprint,
                "f13bf2e1899e9971bc7f81293276e38c90c68041711a59bf175f566aae16b412"
            );
            assert_eq!(
                blue.schedule_policy_fingerprint,
                "c439e6910a2296d6b19cdb26029306910db5bcc474eb0ff26f87bfca341e458d"
            );
            assert_eq!(all.final_economic_score, u64::from(width) + 1);
            assert_eq!(blue.final_economic_score, 2);
            assert_eq!(blue.positions.len(), usize::from(width) + 2);
            assert_eq!(
                blue.positions
                    .iter()
                    .filter(|position| position.economic_score.is_none())
                    .count(),
                usize::from(width) - 1
            );
            assert!(blue
                .positions
                .iter()
                .filter(|position| position.economic_score.is_none())
                .all(|position| position.scheduled_subsidy_atoms == 0));
            assert_eq!(
                blue.total_scheduled_subsidy_atoms,
                total_supply_atoms_for_score(2, &cadence).unwrap()
            );
            assert_eq!(
                all.total_scheduled_subsidy_atoms,
                total_supply_atoms_for_score(u64::from(width) + 1, &cadence).unwrap()
            );
            assert!(all.total_scheduled_subsidy_atoms > blue.total_scheduled_subsidy_atoms);
        }
    }

    // Two consecutive native merge anchors at K=0, using the existing
    // test-only PoW engine. Independent first-quantum issuance pins, not
    // a chosen monetary policy, signed replay, checkpoint, or public GO.
    #[test]
    fn nested_red_merges_preserve_economic_prefix_and_exact_issuance() {
        let cadence = crate::monetary_v3::PRODUCTION_CADENCE_V3;
        let pins = [
            0_u64,
            366_296_897,
            732_593_794,
            1_098_890_691,
            1_465_187_589,
            1_831_484_486,
            2_197_781_383,
            2_564_078_281,
        ];
        // (first sibling width, second sibling width, linear tail).
        for (first_width, second_width, tail) in [(2_u8, 2_u8, true), (3, 2, false)] {
            let genesis = dormant_native_genesis_envelope_v3_ns(CHAIN, NS).unwrap();
            let g = genesis.hash.clone();
            let mut headers = BTreeMap::from([(g.clone(), genesis.header)]);
            let mut expected = vec![(g.clone(), true)];
            let mut parent = g.clone();
            let mut first_join = None;
            let mut missing_side = None;
            let mut prefix = BTreeMap::new();

            for (height, width) in [(1_u64, first_width), (3_u64, second_width)] {
                let mut siblings = Vec::new();
                for index in 0..width {
                    let block = mine(
                        &parent,
                        height,
                        "pulse1miner",
                        format!("{:02x}", height * 16 + u64::from(index)).repeat(32),
                        vec![],
                    );
                    siblings.push(block.hash.clone());
                    headers.insert(block.hash, block.header);
                }
                siblings.sort();
                // Equal target/work/score/height: lowest hash wins this
                // unapproved trial; every other sibling is red at K=0.
                for (index, id) in siblings.iter().enumerate() {
                    expected.push((id.clone(), index == 0));
                }
                let join = mine_with_parents(
                    siblings.clone(),
                    height + 1,
                    "pulse1miner",
                    "ef".repeat(32),
                    vec![],
                );
                parent = join.hash.clone();
                expected.push((parent.clone(), true));
                headers.insert(join.hash, join.header);
                if height == 1 {
                    first_join = Some(parent.clone());
                    missing_side = Some(siblings[1].clone());
                    prefix = headers.clone();
                }
            }

            if tail {
                let block = mine(&parent, 5, "pulse1miner", "ab".repeat(32), vec![]);
                parent = block.hash.clone();
                expected.push((parent.clone(), true));
                headers.insert(block.hash, block.header);
            }
            assert_eq!(headers.len(), 8);
            let first_join = first_join.unwrap();
            let missing_side = missing_side.unwrap();

            for policy in [
                DormantNativeEconomicOrdinalPolicyV3::AllOrderedBlocks,
                DormantNativeEconomicOrdinalPolicyV3::SelectedAndBlueOnly,
            ] {
                let inspect = |tip: &BlockId, corpus: &BTreeMap<BlockId, BlockHeaderV3>| {
                    inspect_dormant_native_economic_schedule(
                        CHAIN,
                        NS,
                        &g,
                        tip,
                        corpus,
                        &cadence,
                        DormantNativeEconomicSchedulePolicyV3 {
                            trial_k: 0,
                            ordinal_policy: policy,
                        },
                    )
                };
                let full = inspect(&parent, &headers).unwrap();
                let before = inspect(&first_join, &prefix).unwrap();
                assert_eq!(full.positions.len(), expected.len());
                let mut score = 0_usize;
                for (index, (position, (id, selected))) in
                    full.positions.iter().zip(&expected).enumerate()
                {
                    assert_eq!(&position.block_hash, id);
                    if index == 0 {
                        assert_eq!(position.economic_score, Some(0));
                        assert_eq!(position.scheduled_subsidy_atoms, 0);
                    } else if *selected
                        || policy == DormantNativeEconomicOrdinalPolicyV3::AllOrderedBlocks
                    {
                        score += 1;
                        assert_eq!(position.economic_score, Some(score as u64));
                        assert_eq!(
                            position.scheduled_subsidy_atoms,
                            pins[score] - pins[score - 1]
                        );
                    } else {
                        assert_eq!(position.economic_score, None);
                        assert_eq!(position.scheduled_subsidy_atoms, 0);
                    }
                }
                let expected_score = match policy {
                    DormantNativeEconomicOrdinalPolicyV3::AllOrderedBlocks => 7,
                    DormantNativeEconomicOrdinalPolicyV3::SelectedAndBlueOnly if tail => 5,
                    DormantNativeEconomicOrdinalPolicyV3::SelectedAndBlueOnly => 4,
                };
                assert_eq!(score, expected_score);
                assert_eq!(full.final_economic_score, expected_score as u64);
                assert_eq!(full.total_scheduled_subsidy_atoms, pins[expected_score]);
                assert_eq!(
                    full.positions[..before.positions.len()],
                    before.positions[..]
                );
                let continuation: u64 = full.positions[before.positions.len()..]
                    .iter()
                    .map(|position| position.scheduled_subsidy_atoms)
                    .sum();
                assert_eq!(
                    before.total_scheduled_subsidy_atoms + continuation,
                    full.total_scheduled_subsidy_atoms
                );

                // The exact corpus must authenticate every reachable header.
                let mut incomplete = headers.clone();
                incomplete.remove(&missing_side);
                assert!(inspect(&parent, &incomplete).is_err());
                let mut mutated = headers.clone();
                mutated.get_mut(&missing_side).unwrap().timestamp_ns += 1;
                assert!(inspect(&parent, &mutated).is_err());
            }
        }
    }

    // Independently pinned issuance for the same two-sibling topology with
    // K=0 and K=1. The join is re-mined with the trial-specific blue score.
    // Header schedule only; no approved K, signed replay, or activation.
    #[test]
    fn sibling_blue_boundary_changes_eligible_economic_issuance() {
        let genesis = dormant_native_genesis_envelope_v3_ns(CHAIN, NS).unwrap();
        let g = genesis.hash.clone();
        let a = mine(&g, 1, "pulse1miner", "11".repeat(32), vec![]);
        let b = mine(&g, 1, "pulse1miner", "22".repeat(32), vec![]);
        let cadence = crate::monetary_v3::PRODUCTION_CADENCE_V3;
        let mut fingerprints = BTreeSet::new();

        for k in [0_usize, 1] {
            let mut headers = BTreeMap::from([
                (g.clone(), genesis.header.clone()),
                (a.hash.clone(), a.header.clone()),
                (b.hash.clone(), b.header.clone()),
            ]);
            let mut join = mine_with_parents(
                vec![a.hash.clone(), b.hash.clone()],
                2,
                "pulse1miner",
                "ef".repeat(32),
                vec![],
            )
            .header;
            join.blue_score = 2 + k as u64;
            let tip = (0..4096)
                .find_map(|nonce| {
                    join.nonce = nonce;
                    let proof = evaluate_v3_header_pow(&join, CHAIN).unwrap();
                    proof.pow.accepted.then_some(proof.block_hash)
                })
                .unwrap();
            headers.insert(tip.clone(), join);
            let inspect = |ordinal_policy| {
                inspect_dormant_native_economic_schedule(
                    CHAIN,
                    NS,
                    &g,
                    &tip,
                    &headers,
                    &cadence,
                    DormantNativeEconomicSchedulePolicyV3 {
                        trial_k: k,
                        ordinal_policy,
                    },
                )
                .unwrap()
            };
            let all = inspect(DormantNativeEconomicOrdinalPolicyV3::AllOrderedBlocks);
            let blue = inspect(DormantNativeEconomicOrdinalPolicyV3::SelectedAndBlueOnly);
            assert_eq!(all.order_digest, blue.order_digest);
            assert_eq!(all.final_economic_score, 3);
            assert_eq!(all.total_scheduled_subsidy_atoms, 1_098_890_691);
            assert_eq!(blue.final_economic_score, 2 + k as u64);
            assert_eq!(
                blue.total_scheduled_subsidy_atoms,
                if k == 0 { 732_593_794 } else { 1_098_890_691 }
            );
            assert_eq!(
                blue.positions
                    .iter()
                    .filter(|position| position.economic_score.is_none())
                    .count(),
                1 - k
            );
            assert!(fingerprints.insert(all.schedule_policy_fingerprint));
            assert!(fingerprints.insert(blue.schedule_policy_fingerprint));
            if k == 1 {
                assert_eq!(all.positions, blue.positions);
            }
        }
        assert_eq!(fingerprints.len(), 4);
    }

    #[test]
    fn hybrid_linear_checkpoint_requires_retained_ancestry_and_both_signatures() {
        use crate::native_v3_checkpoint_external_signature::{
            dormant_native_v3_hybrid_checkpoint_preimage,
            NativeV3ExternallyTrustedHybridCheckpointPin, NativeV3HybridCheckpointClaim,
            NativeV3HybridCheckpointPayload, NativeV3HybridCheckpointSigner,
        };
        use sha2::{Digest, Sha256};

        struct NeverRead;
        impl Read for NeverRead {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                panic!("invalid checkpoint must not consume snapshot bytes");
            }
        }

        let genesis = dormant_native_genesis_envelope_v3_ns(CHAIN, NS).unwrap();
        let g = genesis.hash.clone();
        let b = mine(&g, 1, "pulse1miner", "11".repeat(32), vec![]);
        let tip = b.hash.clone();
        let headers = BTreeMap::from([(g.clone(), genesis.header), (tip.clone(), b.header)]);
        let order =
            derive_dormant_native_gd08_order_from_ghostdag_trial(CHAIN, NS, &g, &tip, &headers, 0)
                .unwrap();
        let snapshot = b"test-only retained prefix snapshot";
        let ed_secret = [27_u8; 32];
        let (pq_public, pq_secret) = crate::ml_dsa_65::keygen_from_seed(&[23; 32]);
        let pq_secret = zeroize::Zeroizing::new(pq_secret);
        let signer = NativeV3HybridCheckpointSigner {
            ed25519: SigningKey::from_bytes(&ed_secret)
                .verifying_key()
                .to_bytes(),
            ml_dsa_65: pq_public.to_vec(),
        };
        let payload = NativeV3HybridCheckpointPayload {
            chain_id: CHAIN.into(),
            genesis_hash: fixture_digest(&g).unwrap(),
            checkpoint_hash: fixture_digest(&tip).unwrap(),
            selected_tip_hash: fixture_digest(&tip).unwrap(),
            snapshot_sha256: Sha256::digest(snapshot).into(),
            consensus_digest: fixture_digest(&order.digest).unwrap(),
            monetary_digest: [15; 32],
            position: NativeV3PreviousAuthenticatedPosition {
                height: 1,
                blue_score: 1,
                sequence: 1,
            },
        };
        let sign = |payload: NativeV3HybridCheckpointPayload| {
            let message = dormant_native_v3_hybrid_checkpoint_preimage(&payload, &signer).unwrap();
            let signature =
                crate::hybrid_authorization::sign_hybrid(&ed_secret, &pq_secret[..], &message)
                    .unwrap();
            (
                NativeV3HybridCheckpointClaim {
                    payload: payload.clone(),
                    signer: signer.clone(),
                    signature,
                },
                NativeV3ExternallyTrustedHybridCheckpointPin {
                    expected_payload: payload,
                    signer: signer.clone(),
                },
            )
        };
        let (claim, pin) = sign(payload.clone());
        let verified = read_dormant_verified_hybrid_linear_checkpoint_prefix_bytes(
            &claim,
            &pin,
            None,
            NS,
            &headers,
            &snapshot[..],
            1024,
        )
        .unwrap();
        assert_eq!(verified.bytes(), snapshot);
        assert!(verified.verdict().snapshot_bytes_verified);
        assert!(!verified.verdict().full_dag_consensus_verified);
        assert!(!verified.verdict().monetary_replay_verified);
        assert!(!verified.verdict().checkpoint_restore_authorized);
        assert!(!verified.verdict().testnet_or_mainnet_launch_authorized);

        let rejects = |claim: &NativeV3HybridCheckpointClaim,
                       pin: &NativeV3ExternallyTrustedHybridCheckpointPin,
                       corpus: &BTreeMap<BlockId, BlockHeaderV3>| {
            assert!(read_dormant_verified_hybrid_linear_checkpoint_prefix_bytes(
                claim, pin, None, NS, corpus, NeverRead, 1024,
            )
            .is_err());
        };
        let mut missing = headers.clone();
        missing.remove(&g);
        rejects(&claim, &pin, &missing);
        let mut forged = claim.clone();
        forged.signature.ml_dsa_65[0] ^= 1;
        rejects(&forged, &pin, &headers);
        let mut wrong_order = payload.clone();
        wrong_order.consensus_digest[0] ^= 1;
        let (wrong_claim, wrong_pin) = sign(wrong_order);
        rejects(&wrong_claim, &wrong_pin, &headers);
        let mut wrong_position = payload;
        wrong_position.position.height = 2;
        let (wrong_claim, wrong_pin) = sign(wrong_position);
        rejects(&wrong_claim, &wrong_pin, &headers);
    }

    #[test]
    fn genesis_only_rejects_invalid_cadence_and_binds_valid_schedule() {
        let genesis = dormant_native_genesis_envelope_v3_ns(CHAIN, NS).unwrap();
        let g = genesis.hash.clone();
        let corpus = BTreeMap::from([(g.clone(), genesis)]);
        let inspect = |cadence: &[MonetaryCadenceSegment]| {
            inspect_dormant_native_linear_monetary_trial(CHAIN, NS, &g, &g, &corpus, cadence)
        };

        let first = inspect(&CADENCE).unwrap();
        assert_eq!(first.monetary_score, 0);
        assert_eq!(first.total_subsidy_atoms, 0);
        assert_eq!(first.pending_reward_atoms, 0);
        assert_eq!(first.spendable_atoms, 0);
        assert_eq!(
            first.cadence_fingerprint,
            monetary_cadence_fingerprint_v3(&CADENCE).unwrap()
        );
        let mut changed = CADENCE;
        changed[0].target_interval_ns += 1;
        let second = inspect(&changed).unwrap();
        assert_eq!(first.state_root, second.state_root);
        assert_eq!(first.order_digest, second.order_digest);
        assert_ne!(first.cadence_fingerprint, second.cadence_fingerprint);

        let mut invalid_start = CADENCE;
        invalid_start[0].activation_score = 1;
        let mut invalid_interval = CADENCE;
        invalid_interval[0].target_interval_ns = 0;
        assert!(inspect(&[]).is_err());
        assert!(inspect(&invalid_start).is_err());
        assert!(inspect(&invalid_interval).is_err());
        assert!(inspect(&[CADENCE[0], CADENCE[0]]).is_err());
        let oversized: Vec<_> = (0..=MAX_TRIAL_CADENCE_SEGMENTS)
            .map(|score| MonetaryCadenceSegment {
                activation_score: score as u64,
                target_interval_ns: CADENCE[0].target_interval_ns,
            })
            .collect();
        assert!(inspect(&oversized).is_err());
    }

    // Test-only snapshot encoding, not a production wire format. The
    // independently reconstructed spendable coins are sorted by outpoint;
    // the full creation history and ordered pending queue are retained.
    fn linear_checkpoint_fixture_bytes(replay: &LinearReplayState) -> Result<Vec<u8>, PulseError> {
        let mut coins = replay.state.utxos.values().collect::<Vec<_>>();
        coins.sort_unstable_by(|a, b| a.outpoint.cmp(&b.outpoint));
        serde_json::to_vec(&(
            "PulseDAG:UNAPPROVED:linear-checkpoint-fixture:v2",
            &replay.report.state_root,
            replay.report.applied_transfers,
            coins,
            &replay.created,
            &replay.pending,
        ))
        .map_err(|error| invalid(error.to_string()))
    }

    fn fixture_digest(value: &str) -> Result<[u8; 32], PulseError> {
        hex::decode(value)
            .map_err(|error| invalid(error.to_string()))?
            .try_into()
            .map_err(|_| invalid("fixture digest width"))
    }

    // This composition deliberately requires the full unpruned corpus.
    // Neither the signed claim nor snapshot bytes supply the replay state.
    fn verify_signed_linear_checkpoint_fixture(
        claim: &crate::native_v3_checkpoint_external_signature::NativeV3CheckpointSignedClaim,
        pin: &crate::native_v3_checkpoint_external_signature::NativeV3ExternallyTrustedCheckpointPin,
        snapshot: &[u8],
        genesis: &str,
        tip: &BlockId,
        corpus: &BTreeMap<BlockId, BlockEnvelopeV3>,
    ) -> Result<(), PulseError> {
        use crate::native_v3_checkpoint_snapshot_bytes_trial::{
            read_dormant_verified_checkpoint_bytes, DORMANT_CHECKPOINT_SNAPSHOT_MAX_BYTES,
        };

        let verified = read_dormant_verified_checkpoint_bytes(
            claim,
            pin,
            None,
            std::io::Cursor::new(snapshot),
            DORMANT_CHECKPOINT_SNAPSHOT_MAX_BYTES,
        )?;
        let replay = replay_linear_state(CHAIN, NS, genesis, tip, corpus, &CADENCE)?;
        // This fixture's checkpoint is the selected linear tip itself.
        // The linear candidate starts at score zero; every non-genesis
        // block contributes exactly one. GD08 digest is NOT full consensus.
        if claim.chain_id != CHAIN
            || claim.genesis_hash != fixture_digest(genesis)?
            || claim.checkpoint_hash != fixture_digest(tip)?
            || claim.selected_tip_hash != fixture_digest(tip)?
            || claim.checkpoint_height != corpus[tip].header.height
            || claim.blue_score != replay.report.monetary_score
            || claim.consensus_digest != fixture_digest(&replay.report.order_digest)?
            || claim.monetary_digest
                != fixture_digest(&linear_checkpoint_commitment(
                    CHAIN, NS, genesis, tip, &replay,
                ))?
            || verified.bytes() != linear_checkpoint_fixture_bytes(&replay)?.as_slice()
        {
            return Err(invalid("signed checkpoint differs from full linear replay"));
        }
        assert!(!verified.verdict().checkpoint_restore_authorized);
        assert!(!verified.verdict().testnet_or_mainnet_launch_authorized);
        Ok(())
    }

    fn assert_signed_linear_checkpoint_matches_history(
        genesis: &str,
        tip: &BlockId,
        corpus: &BTreeMap<BlockId, BlockEnvelopeV3>,
    ) {
        use crate::native_v3_checkpoint_external_signature::{
            dormant_native_v3_checkpoint_signature_preimage, NativeV3CheckpointSignedClaim,
            NativeV3ExternallyTrustedCheckpointPin,
        };
        use sha2::{Digest, Sha256};

        let replay = replay_linear_state(CHAIN, NS, genesis, tip, corpus, &CADENCE).unwrap();
        let snapshot = linear_checkpoint_fixture_bytes(&replay).unwrap();
        let key = SigningKey::from_bytes(&[37; 32]);
        let mut claim = NativeV3CheckpointSignedClaim {
            chain_id: CHAIN.into(),
            genesis_hash: fixture_digest(genesis).unwrap(),
            checkpoint_hash: fixture_digest(tip).unwrap(),
            selected_tip_hash: fixture_digest(tip).unwrap(),
            snapshot_sha256: Sha256::digest(&snapshot).into(),
            consensus_digest: fixture_digest(&replay.report.order_digest).unwrap(),
            monetary_digest: fixture_digest(&linear_checkpoint_commitment(
                CHAIN, NS, genesis, tip, &replay,
            ))
            .unwrap(),
            checkpoint_height: corpus[tip].header.height,
            blue_score: replay.report.monetary_score,
            sequence: 1,
            claimed_public_key: key.verifying_key().to_bytes(),
            signature: [0; 64],
        };
        let sign = |claim: &mut NativeV3CheckpointSignedClaim| {
            let message = dormant_native_v3_checkpoint_signature_preimage(claim).unwrap();
            claim.signature = key.sign(&message).to_bytes();
        };
        sign(&mut claim);
        let pin = NativeV3ExternallyTrustedCheckpointPin {
            chain_id: CHAIN.into(),
            genesis_hash: fixture_digest(genesis).unwrap(),
            signer_public_key: key.verifying_key().to_bytes(),
            checkpoint_hash: fixture_digest(tip).unwrap(),
            selected_tip_hash: fixture_digest(tip).unwrap(),
            snapshot_sha256: Sha256::digest(&snapshot).into(),
            consensus_digest: fixture_digest(&replay.report.order_digest).unwrap(),
            monetary_digest: fixture_digest(&linear_checkpoint_commitment(
                CHAIN, NS, genesis, tip, &replay,
            ))
            .unwrap(),
            minimum_height: corpus[tip].header.height,
            minimum_blue_score: replay.report.monetary_score,
            minimum_sequence: 1,
        };
        verify_signed_linear_checkpoint_fixture(&claim, &pin, &snapshot, genesis, tip, corpus)
            .unwrap();

        // Even a newly valid signature and matching external digest pin
        // cannot substitute a false monetary commitment for full replay.
        let mut wrong = claim.clone();
        wrong.monetary_digest[0] ^= 1;
        sign(&mut wrong);
        let mut wrong_pin = pin.clone();
        wrong_pin.monetary_digest = wrong.monetary_digest;
        assert!(verify_signed_linear_checkpoint_fixture(
            &wrong, &wrong_pin, &snapshot, genesis, tip, corpus,
        )
        .is_err());

        // A signed replacement snapshot with the genuine monetary digest
        // is still not the canonical state bytes reconstructed from history.
        let mut altered = snapshot.clone();
        altered.push(b' ');
        let mut wrong = claim.clone();
        wrong.snapshot_sha256 = Sha256::digest(&altered).into();
        sign(&mut wrong);
        let mut wrong_pin = pin.clone();
        wrong_pin.snapshot_sha256 = wrong.snapshot_sha256;
        assert!(verify_signed_linear_checkpoint_fixture(
            &wrong, &wrong_pin, &altered, genesis, tip, corpus,
        )
        .is_err());

        let mut truncated = corpus.clone();
        truncated.remove(genesis);
        assert!(verify_signed_linear_checkpoint_fixture(
            &claim, &pin, &snapshot, genesis, tip, &truncated,
        )
        .is_err());
    }

    // Test-only body-pruned continuation. Retain the entire authenticated
    // header chain; serialize the monetary checkpoint, discard its bodies,
    // reconstruct the state using the separately pinned report/commitment,
    // and apply only the two remaining signed/maturity transition blocks.
    // This does NOT establish pruning finality or an external trust policy.
    // A test-only snapshot decoder. Rebuild the report without the
    // historical body replay or a caller-supplied copy of its report.
    fn reconstruct_checkpoint_fixture(
        verified: &DormantVerifiedCheckpointBytes,
        order_digest: String,
        header: &BlockHeaderV3,
        pin: &NativeV3ExternallyTrustedCheckpointPin,
    ) -> Result<LinearReplayState, PulseError> {
        type Fixture = (
            String,
            String,
            usize,
            Vec<Utxo>,
            BTreeSet<OutPoint>,
            VecDeque<(u64, Utxo)>,
        );
        let (domain, root, applied_transfers, coins, created, pending): Fixture =
            serde_json::from_slice(verified.bytes()).map_err(|e| invalid(e.to_string()))?;
        let score = header.blue_score;
        if domain != "PulseDAG:UNAPPROVED:linear-checkpoint-fixture:v2"
            || root != header.state_root
            || order_digest != hex::encode(pin.consensus_digest)
            || score != header.height
            || score >= MAX_TRIAL_BLOCKS as u64
            || applied_transfers > MAX_TRIAL_ORDINARY_ITEMS
            || created.len() > MAX_TRIAL_ORDINARY_ITEMS + MAX_TRIAL_BLOCKS
        {
            return Err(invalid("invalid reconstructed checkpoint metadata"));
        }
        let mut state = UtxoState::default();
        for coin in coins {
            if !created.contains(&coin.outpoint) || coin.height > score {
                return Err(invalid("invalid reconstructed checkpoint coin history"));
            }
            insert_coin(&mut state, coin)?;
        }
        if state.compute_state_root_v3()? != root {
            return Err(invalid("reconstructed checkpoint state root mismatch"));
        }
        let mut pending_outpoints = BTreeSet::new();
        let mut expected_pending_scores = Vec::new();
        for reward_score in 1..=score {
            if !economic_maturity_reached(reward_score, score, &CADENCE)
                .map_err(|e| invalid(e.to_string()))?
            {
                expected_pending_scores.push(reward_score);
            }
        }
        if pending.iter().map(|(s, _)| *s).collect::<Vec<_>>() != expected_pending_scores {
            return Err(invalid(
                "reconstructed checkpoint maturity schedule mismatch",
            ));
        }
        for (reward_score, coin) in &pending {
            if !coin.coinbase
                || coin.height != *reward_score
                || !created.contains(&coin.outpoint)
                || state.utxos.contains_key(&coin.outpoint)
                || !pending_outpoints.insert(coin.outpoint.clone())
            {
                return Err(invalid("invalid reconstructed pending reward history"));
            }
        }
        let spendable: u128 = state.utxos.values().map(|c| u128::from(c.amount)).sum();
        let reserved: u128 = pending.iter().map(|(_, c)| u128::from(c.amount)).sum();
        let scheduled =
            total_supply_atoms_for_score(score, &CADENCE).map_err(|e| invalid(e.to_string()))?;
        if spendable + reserved != u128::from(scheduled) {
            return Err(invalid("reconstructed checkpoint supply mismatch"));
        }
        let replay = LinearReplayState {
            report: DormantNativeLinearMonetaryReportV3 {
                order_digest,
                cadence_fingerprint: monetary_cadence_fingerprint_v3(&CADENCE)
                    .map_err(|e| invalid(e.to_string()))?,
                state_root: root,
                monetary_score: score,
                total_subsidy_atoms: scheduled,
                spendable_atoms: u64::try_from(spendable)
                    .map_err(|_| invalid("spendable overflow"))?,
                pending_reward_atoms: u64::try_from(reserved)
                    .map_err(|_| invalid("pending overflow"))?,
                mature_rewards: score as usize - pending.len(),
                applied_transfers,
            },
            state,
            created,
            pending,
        };
        let commitment = linear_checkpoint_commitment(
            &pin.chain_id,
            NS,
            &hex::encode(pin.genesis_hash),
            &hex::encode(pin.checkpoint_hash),
            &replay,
        );
        if commitment != hex::encode(pin.monetary_digest)
            || linear_checkpoint_fixture_bytes(&replay)? != verified.bytes()
        {
            return Err(invalid("reconstructed checkpoint commitment mismatch"));
        }
        Ok(replay)
    }

    fn assert_linear_body_pruned_continuation(
        genesis: &str,
        tip: &BlockId,
        corpus: &BTreeMap<BlockId, BlockEnvelopeV3>,
    ) {
        let headers: BTreeMap<_, _> = corpus
            .iter()
            .map(|(hash, body)| (hash.clone(), body.header.clone()))
            .collect();
        let full = replay_linear_state(CHAIN, NS, genesis, tip, corpus, &CADENCE).unwrap();
        let expected = linear_checkpoint_commitment(CHAIN, NS, genesis, tip, &full);
        let order = derive_dormant_native_gd08_order_from_ghostdag_trial(
            CHAIN, NS, genesis, tip, &headers, 0,
        )
        .unwrap();
        assert_eq!(order.ordered.len(), 5);
        let checkpoint = &order.ordered[2];
        let mut bodies = corpus.clone();
        let prefix = order.ordered[..=2]
            .iter()
            .map(|hash| (hash.clone(), bodies.remove(hash).unwrap()))
            .collect();
        let opening =
            replay_linear_state(CHAIN, NS, genesis, checkpoint, &prefix, &CADENCE).unwrap();
        let pinned_report = opening.report.clone();
        let pinned_commitment =
            linear_checkpoint_commitment(CHAIN, NS, genesis, checkpoint, &opening);
        let snapshot = linear_checkpoint_fixture_bytes(&opening).unwrap();

        use crate::native_v3_checkpoint_external_signature::{
            dormant_native_v3_checkpoint_signature_preimage, NativeV3CheckpointSignedClaim,
            NativeV3ExternallyTrustedCheckpointPin,
        };
        use crate::native_v3_checkpoint_snapshot_bytes_trial::DORMANT_CHECKPOINT_SNAPSHOT_MAX_BYTES;
        use sha2::{Digest, Sha256};

        // Fixed test signer, local full-replay reference pins. These pins
        // model an independently distributed checkpoint; there is no actual
        // external trust distribution or production restore policy here.
        let key = SigningKey::from_bytes(&[41; 32]);
        let pin = NativeV3ExternallyTrustedCheckpointPin {
            chain_id: CHAIN.into(),
            genesis_hash: fixture_digest(genesis).unwrap(),
            signer_public_key: key.verifying_key().to_bytes(),
            checkpoint_hash: fixture_digest(checkpoint).unwrap(),
            selected_tip_hash: fixture_digest(checkpoint).unwrap(),
            snapshot_sha256: Sha256::digest(&snapshot).into(),
            consensus_digest: fixture_digest(&pinned_report.order_digest).unwrap(),
            monetary_digest: fixture_digest(&pinned_commitment).unwrap(),
            minimum_height: 2,
            minimum_blue_score: 2,
            minimum_sequence: 1,
        };
        let mut claim = NativeV3CheckpointSignedClaim {
            chain_id: CHAIN.into(),
            genesis_hash: fixture_digest(genesis).unwrap(),
            checkpoint_hash: fixture_digest(checkpoint).unwrap(),
            selected_tip_hash: fixture_digest(checkpoint).unwrap(),
            snapshot_sha256: Sha256::digest(&snapshot).into(),
            consensus_digest: fixture_digest(&opening.report.order_digest).unwrap(),
            monetary_digest: fixture_digest(&pinned_commitment).unwrap(),
            checkpoint_height: headers[checkpoint].height,
            blue_score: opening.report.monetary_score,
            sequence: 1,
            claimed_public_key: key.verifying_key().to_bytes(),
            signature: [0; 64],
        };
        claim.signature = key
            .sign(&dormant_native_v3_checkpoint_signature_preimage(&claim).unwrap())
            .to_bytes();
        drop(opening);
        drop(prefix);

        // Verify the retained header prefix independently, without bodies.
        let prefix_headers = order.ordered[..=2]
            .iter()
            .map(|hash| (hash.clone(), headers[hash].clone()))
            .collect();
        let prefix_order = derive_dormant_native_gd08_order_from_ghostdag_trial(
            CHAIN,
            NS,
            genesis,
            checkpoint,
            &prefix_headers,
            0,
        )
        .unwrap();
        assert_eq!(prefix_order.digest, pinned_report.order_digest);
        assert_eq!(
            claim.consensus_digest,
            fixture_digest(&prefix_order.digest).unwrap()
        );
        assert_eq!(claim.checkpoint_height, headers[checkpoint].height);
        assert_eq!(claim.blue_score, headers[checkpoint].blue_score);
        let verify = |claim: &NativeV3CheckpointSignedClaim, bytes: &[u8]| {
            read_dormant_verified_linear_checkpoint_prefix_bytes(
                claim,
                &pin,
                None,
                NS,
                &prefix_headers,
                std::io::Cursor::new(bytes),
                DORMANT_CHECKPOINT_SNAPSHOT_MAX_BYTES,
            )
        };
        let mut wrong_position = claim.clone();
        wrong_position.checkpoint_height += 1;
        wrong_position.signature = key
            .sign(&dormant_native_v3_checkpoint_signature_preimage(&wrong_position).unwrap())
            .to_bytes();
        assert!(verify(&wrong_position, &snapshot).is_err());
        let mut wrong_score = claim.clone();
        wrong_score.blue_score += 1;
        wrong_score.signature = key
            .sign(&dormant_native_v3_checkpoint_signature_preimage(&wrong_score).unwrap())
            .to_bytes();
        assert!(verify(&wrong_score, &snapshot).is_err());
        let mut missing_headers = prefix_headers.clone();
        missing_headers.remove(&order.ordered[1]);
        assert!(read_dormant_verified_linear_checkpoint_prefix_bytes(
            &claim,
            &pin,
            None,
            NS,
            &missing_headers,
            std::io::Cursor::new(&snapshot),
            DORMANT_CHECKPOINT_SNAPSHOT_MAX_BYTES,
        )
        .is_err());
        let mut altered = snapshot.clone();
        altered.push(b' ');
        assert!(verify(&claim, &altered).is_err());
        let mut wrong = claim.clone();
        wrong.monetary_digest[0] ^= 1;
        wrong.signature = key
            .sign(&dormant_native_v3_checkpoint_signature_preimage(&wrong).unwrap())
            .to_bytes();
        assert!(verify(&wrong, &snapshot).is_err());
        let verified = verify(&claim, &snapshot).unwrap();
        assert!(!verified.verdict().checkpoint_restore_authorized);
        assert!(!verified.verdict().testnet_or_mainnet_launch_authorized);

        let mut resumed = reconstruct_checkpoint_fixture(
            &verified,
            prefix_order.digest,
            &headers[checkpoint],
            &pin,
        )
        .unwrap();
        assert_eq!(resumed.report, pinned_report);
        // Independently signed but false monetary metadata must fail even
        // when the new snapshot hash and signature match the supplied pin.
        resumed.report.applied_transfers += 1;
        let false_bytes = linear_checkpoint_fixture_bytes(&resumed).unwrap();
        let false_commitment =
            linear_checkpoint_commitment(CHAIN, NS, genesis, checkpoint, &resumed);
        assert_ne!(false_commitment, pinned_commitment);
        resumed.report.applied_transfers -= 1;
        let mut false_pin = pin.clone();
        false_pin.snapshot_sha256 = Sha256::digest(&false_bytes).into();
        let mut false_claim = claim.clone();
        false_claim.snapshot_sha256 = false_pin.snapshot_sha256;
        false_claim.signature = key
            .sign(&dormant_native_v3_checkpoint_signature_preimage(&false_claim).unwrap())
            .to_bytes();
        let false_verified = read_dormant_verified_linear_checkpoint_prefix_bytes(
            &false_claim,
            &false_pin,
            None,
            NS,
            &prefix_headers,
            std::io::Cursor::new(&false_bytes),
            DORMANT_CHECKPOINT_SNAPSHOT_MAX_BYTES,
        )
        .unwrap();
        let error = reconstruct_checkpoint_fixture(
            &false_verified,
            resumed.report.order_digest.clone(),
            &headers[checkpoint],
            &false_pin,
        )
        .err()
        .expect("false transfer count must fail");
        assert!(error
            .to_string()
            .contains("reconstructed checkpoint commitment mismatch"));
        // The same canonical bytes must decode when the independent pin
        // intentionally agrees with the false transfer count. This isolates
        // the commitment check rather than a serialization failure.
        false_pin.monetary_digest = fixture_digest(&false_commitment).unwrap();
        false_claim.monetary_digest = false_pin.monetary_digest;
        false_claim.signature = key
            .sign(&dormant_native_v3_checkpoint_signature_preimage(&false_claim).unwrap())
            .to_bytes();
        let consistently_pinned = read_dormant_verified_linear_checkpoint_prefix_bytes(
            &false_claim,
            &false_pin,
            None,
            NS,
            &prefix_headers,
            std::io::Cursor::new(&false_bytes),
            DORMANT_CHECKPOINT_SNAPSHOT_MAX_BYTES,
        )
        .unwrap();
        let false_replay = reconstruct_checkpoint_fixture(
            &consistently_pinned,
            resumed.report.order_digest.clone(),
            &headers[checkpoint],
            &false_pin,
        )
        .unwrap();
        assert_eq!(
            false_replay.report.applied_transfers,
            resumed.report.applied_transfers + 1
        );
        assert_eq!(bodies.len(), 2);
        for (index, hash) in order.ordered.iter().enumerate().skip(3) {
            let block = bodies.remove(hash).unwrap();
            assert_eq!(&block.hash, hash);
            assert_eq!(block.header.parents, vec![order.ordered[index - 1].clone()]);
            assert_eq!(
                serde_json::to_vec(&block.header).unwrap(),
                serde_json::to_vec(&headers[hash]).unwrap()
            );
            validate_dormant_native_v3_monetary_body_preflight(&block, CHAIN).unwrap();
            apply_linear_trial_block(&mut resumed, CHAIN, &block, index as u64, &CADENCE).unwrap();
        }
        assert!(bodies.is_empty());
        resumed.report.order_digest = order.digest;
        assert_eq!(resumed.report, full.report);
        assert_eq!(
            linear_checkpoint_commitment(CHAIN, NS, genesis, tip, &resumed),
            expected
        );
    }

    // Synthetic codec fixture only: independent Python hashlib/struct
    // preimage (851 bytes). This is not a valid chain or restored state.
    #[test]
    fn linear_checkpoint_commitment_matches_independent_encoding_vector() {
        let earlier = OutPoint {
            txid: "aa".repeat(32),
            index: 2,
        };
        let pending = OutPoint {
            txid: "bb".repeat(32),
            index: 0,
        };
        let replay = LinearReplayState {
            report: DormantNativeLinearMonetaryReportV3 {
                order_digest: "44".repeat(32),
                cadence_fingerprint: "33".repeat(32),
                state_root: "55".repeat(32),
                monetary_score: 5,
                total_subsidy_atoms: 100,
                pending_reward_atoms: 30,
                spendable_atoms: 70,
                mature_rewards: 3,
                applied_transfers: 1,
            },
            state: UtxoState::default(),
            created: BTreeSet::from([pending.clone(), earlier]),
            pending: VecDeque::from([(
                5,
                Utxo {
                    outpoint: pending,
                    address: "pulse1vector".into(),
                    amount: 30,
                    coinbase: true,
                    height: 5,
                },
            )]),
        };
        assert_eq!(
            linear_checkpoint_commitment(
                "checkpoint-vector",
                123,
                &"11".repeat(32),
                &"22".repeat(32),
                &replay,
            ),
            "f43b02955245e5d90054236cb3e715123066b1542fb0882c6b6356d489b40206"
        );
    }

    #[test]
    fn native_reward_matures_then_signed_spend_and_fee_preserve_supply() {
        let genesis = dormant_native_genesis_envelope_v3_ns(CHAIN, NS).unwrap();
        let g = genesis.hash.clone();
        let key = SigningKey::from_bytes(&[19u8; 32]);
        let owner = address_from_public_key(&hex::encode(key.verifying_key().to_bytes()));
        let mut expected = UtxoState::default();
        let empty = expected.compute_state_root_v3().unwrap();
        let b1 = mine(&g, 1, &owner, empty.clone(), vec![]);
        let subsidy1 = subsidy_atoms_for_score(1, &CADENCE).unwrap();
        let r1 = reward(&b1, subsidy1);
        insert_coin(&mut expected, r1.clone()).unwrap();
        let b2 = mine(
            &b1.hash,
            2,
            &owner,
            expected.compute_state_root_v3().unwrap(),
            vec![],
        );
        let spend = signed_spend(&key, &r1.outpoint, subsidy1);
        // Block 2 is the maturity boundary: its reward of block 1 releases after the
        // spends. The same signed spend there is skipped, pays no fee and leaves the
        // block valid. A bad signature or an unknown input still rejects the block.
        let matured = expected.compute_state_root_v3().unwrap();
        let mut forged = spend.clone();
        forged.inputs[0].signature = "00".repeat(64);
        forged.txid = compute_txid_v2(&forged, CHAIN).unwrap();
        let mut other = r1.outpoint.clone();
        other.index += 1;
        let unknown = signed_spend(&key, &other, subsidy1);
        for (tx, root, valid) in [
            (&spend, &matured, true),
            (&spend, &empty, false),
            (&forged, &matured, false),
            (&unknown, &matured, false),
        ] {
            let early = mine(&b1.hash, 2, &owner, root.clone(), vec![tx.clone()]);
            let corpus = BTreeMap::from([
                (g.clone(), genesis.clone()),
                (b1.hash.clone(), b1.clone()),
                (early.hash.clone(), early.clone()),
            ]);
            let replay = inspect_dormant_native_linear_monetary_trial(
                CHAIN,
                NS,
                &g,
                &early.hash,
                &corpus,
                &CADENCE,
            );
            assert_eq!(replay.is_ok(), valid);
            if let Ok(report) = replay {
                assert_eq!((report.applied_transfers, report.mature_rewards), (0, 1));
                assert_eq!(report.spendable_atoms, subsidy1);
                assert_eq!(
                    report.pending_reward_atoms,
                    subsidy_atoms_for_score(2, &CADENCE).unwrap()
                );
                // The input is live one block later, but its identity is used up.
                let repeat = mine(&early.hash, 3, &owner, empty.clone(), vec![tx.clone()]);
                let mut corpus = corpus.clone();
                corpus.insert(repeat.hash.clone(), repeat.clone());
                let repeated = inspect_dormant_native_linear_monetary_trial(
                    CHAIN,
                    NS,
                    &g,
                    &repeat.hash,
                    &corpus,
                    &CADENCE,
                );
                assert!(repeated
                    .unwrap_err()
                    .to_string()
                    .contains("repeated output history"));
            }
        }

        expected = UtxoState::default();
        insert_coin(
            &mut expected,
            Utxo {
                outpoint: OutPoint {
                    txid: spend.txid.clone(),
                    index: 0,
                },
                address: spend.outputs[0].address.clone(),
                amount: spend.outputs[0].amount,
                coinbase: false,
                height: 3,
            },
        )
        .unwrap();
        insert_coin(
            &mut expected,
            reward(&b2, subsidy_atoms_for_score(2, &CADENCE).unwrap()),
        )
        .unwrap();
        let b3 = mine(
            &b2.hash,
            3,
            &owner,
            expected.compute_state_root_v3().unwrap(),
            vec![spend.clone()],
        );
        insert_coin(
            &mut expected,
            reward(&b3, subsidy_atoms_for_score(3, &CADENCE).unwrap() + 1),
        )
        .unwrap();
        let b4 = mine(
            &b3.hash,
            4,
            &owner,
            expected.compute_state_root_v3().unwrap(),
            vec![],
        );
        let corpus = BTreeMap::from([
            (g.clone(), genesis),
            (b1.hash.clone(), b1),
            (b2.hash.clone(), b2),
            (b3.hash.clone(), b3.clone()),
            (b4.hash.clone(), b4.clone()),
        ]);
        let observed = inspect_dormant_native_linear_monetary_trial(
            CHAIN, NS, &g, &b4.hash, &corpus, &CADENCE,
        )
        .unwrap();
        assert_eq!(observed.applied_transfers, 1);
        assert_eq!(observed.mature_rewards, 3);
        assert_eq!(
            observed.state_root,
            expected.compute_state_root_v3().unwrap()
        );
        assert_eq!(
            observed.pending_reward_atoms,
            subsidy_atoms_for_score(4, &CADENCE).unwrap()
        );
        assert_eq!(
            observed.total_subsidy_atoms,
            observed.spendable_atoms + observed.pending_reward_atoms
        );

        assert_signed_linear_checkpoint_matches_history(&g, &b4.hash, &corpus);
        assert_linear_body_pruned_continuation(&g, &b4.hash, &corpus);

        let committed = inspect_dormant_native_linear_checkpoint_commitment(
            CHAIN, NS, &g, &b4.hash, &corpus, &CADENCE,
        )
        .unwrap();
        let policy = DormantNativeEconomicSchedulePolicyV3 {
            trial_k: 0,
            ordinal_policy: DormantNativeEconomicOrdinalPolicyV3::SelectedAndBlueOnly,
        };
        let admission = inspect_dormant_native_candidate_admission_report(
            CHAIN, NS, &g, &b4.hash, &corpus, &CADENCE, policy,
        )
        .unwrap();
        assert_eq!(admission.merge_stages, 0);
        assert_eq!(admission.candidate_hash, b4.hash);
        assert_eq!(admission.monetary, observed);
        assert_ne!(admission.monetary_commitment, committed);
        let mut wrong_header = b4.header.clone();
        wrong_header.difficulty = 0x203f_ffff;
        wrong_header.nonce = (0..4096)
            .find(|nonce| {
                wrong_header.nonce = *nonce;
                evaluate_v3_header_pow(&wrong_header, CHAIN)
                    .unwrap()
                    .pow
                    .accepted
            })
            .unwrap();
        let wrong = build_block_envelope_v3(CHAIN, wrong_header, b4.transactions.clone()).unwrap();
        let mut wrong_corpus = corpus.clone();
        wrong_corpus.remove(&b4.hash);
        wrong_corpus.insert(wrong.hash.clone(), wrong.clone());
        assert!(inspect_dormant_native_linear_monetary_trial(
            CHAIN,
            NS,
            &g,
            &wrong.hash,
            &wrong_corpus,
            &CADENCE,
        )
        .is_ok());
        let error = inspect_dormant_native_candidate_admission_report(
            CHAIN,
            NS,
            &g,
            &wrong.hash,
            &wrong_corpus,
            &CADENCE,
            policy,
        )
        .unwrap_err();
        assert!(error.to_string().contains("unexpected difficulty"));
        let reversed = corpus
            .iter()
            .rev()
            .map(|(hash, body)| (hash.clone(), body.clone()))
            .collect();
        assert_eq!(
            inspect_dormant_native_linear_checkpoint_commitment(
                CHAIN, NS, &g, &b4.hash, &reversed, &CADENCE,
            )
            .unwrap(),
            committed
        );
        let mut full = replay_linear_state(CHAIN, NS, &g, &b4.hash, &corpus, &CADENCE).unwrap();
        assert_eq!(
            linear_checkpoint_commitment(CHAIN, NS, &g, &b4.hash, &full),
            committed
        );
        // Changing only the beneficiary preserves both the spendable root
        // and total pending amount but must change the checkpoint commitment.
        full.pending.front_mut().unwrap().1.address = "pulse1different".into();
        assert_eq!(
            full.state.compute_state_root_v3().unwrap(),
            observed.state_root
        );
        assert_ne!(
            linear_checkpoint_commitment(CHAIN, NS, &g, &b4.hash, &full),
            committed
        );
        let mut full = replay_linear_state(CHAIN, NS, &g, &b4.hash, &corpus, &CADENCE).unwrap();
        // The already spent reward is absent from the spendable state but
        // must remain in the creation history to prevent outpoint reuse.
        assert!(full.created.remove(&r1.outpoint));
        assert_eq!(
            full.state.compute_state_root_v3().unwrap(),
            observed.state_root
        );
        assert_ne!(
            linear_checkpoint_commitment(CHAIN, NS, &g, &b4.hash, &full),
            committed
        );

        let replay = mine(
            &b3.hash,
            4,
            &owner,
            b4.header.state_root.clone(),
            vec![spend],
        );
        let mut bad = corpus.clone();
        bad.remove(&b4.hash);
        bad.insert(replay.hash.clone(), replay.clone());
        assert!(inspect_dormant_native_linear_monetary_trial(
            CHAIN,
            NS,
            &g,
            &replay.hash,
            &bad,
            &CADENCE,
        )
        .is_err());
        let forged = mine(&b3.hash, 4, &owner, "f".repeat(64), vec![]);
        bad.remove(&replay.hash);
        bad.insert(forged.hash.clone(), forged.clone());
        assert!(inspect_dormant_native_linear_monetary_trial(
            CHAIN,
            NS,
            &g,
            &forged.hash,
            &bad,
            &CADENCE,
        )
        .is_err());
    }

    #[test]
    fn disjoint_sibling_spends_preserve_both_outputs_and_exact_fees() {
        let genesis = dormant_native_genesis_envelope_v3_ns(CHAIN, NS).unwrap();
        let g = genesis.hash.clone();
        let key = SigningKey::from_bytes(&[23u8; 32]);
        let owner = address_from_public_key(&hex::encode(key.verifying_key().to_bytes()));
        let mut opening = UtxoState::default();
        let b1 = mine(
            &g,
            1,
            &owner,
            opening.compute_state_root_v3().unwrap(),
            vec![],
        );
        let r1 = reward(&b1, subsidy_atoms_for_score(1, &CADENCE).unwrap());
        insert_coin(&mut opening, r1.clone()).unwrap();
        let b2 = mine(
            &b1.hash,
            2,
            &owner,
            opening.compute_state_root_v3().unwrap(),
            vec![],
        );
        let r2 = reward(&b2, subsidy_atoms_for_score(2, &CADENCE).unwrap());
        insert_coin(&mut opening, r2.clone()).unwrap();
        let b3 = mine(
            &b2.hash,
            3,
            &owner,
            opening.compute_state_root_v3().unwrap(),
            vec![],
        );
        let r3 = reward(&b3, subsidy_atoms_for_score(3, &CADENCE).unwrap());
        let mut a_tx = signed_spend(&key, &r1.outpoint, r1.amount);
        a_tx.outputs[0].address = owner.clone();
        a_tx.inputs[0].signature = hex::encode(
            key.sign(&signing_message_v2(&a_tx, CHAIN).unwrap())
                .to_bytes(),
        );
        a_tx.txid = compute_txid_v2(&a_tx, CHAIN).unwrap();
        let mut b_tx = signed_spend(&key, &r2.outpoint, r2.amount);
        b_tx.fee = 3;
        b_tx.outputs[0].amount = r2.amount - 3;
        b_tx.outputs[0].address = "pulse1otherrecipient".into();
        b_tx.inputs[0].signature = hex::encode(
            key.sign(&signing_message_v2(&b_tx, CHAIN).unwrap())
                .to_bytes(),
        );
        b_tx.txid = compute_txid_v2(&b_tx, CHAIN).unwrap();

        let output = |tx: &Transaction| Utxo {
            outpoint: OutPoint {
                txid: tx.txid.clone(),
                index: 0,
            },
            address: tx.outputs[0].address.clone(),
            amount: tx.outputs[0].amount,
            coinbase: false,
            height: 4,
        };
        // Construct each branch root independently of the replay function.
        let branch_root = |tx: &Transaction, unspent: &Utxo| {
            let mut state = UtxoState::default();
            insert_coin(&mut state, unspent.clone()).unwrap();
            insert_coin(&mut state, r3.clone()).unwrap();
            insert_coin(&mut state, output(tx)).unwrap();
            state.compute_state_root_v3().unwrap()
        };
        let a = mine(
            &b3.hash,
            4,
            &owner,
            branch_root(&a_tx, &r2),
            vec![a_tx.clone()],
        );
        let b = mine(
            &b3.hash,
            4,
            &owner,
            branch_root(&b_tx, &r1),
            vec![b_tx.clone()],
        );
        let join = mine_with_parents(
            vec![a.hash.clone(), b.hash.clone()],
            5,
            &owner,
            "ab".repeat(32),
            vec![],
        );
        let corpus = BTreeMap::from([
            (g.clone(), genesis),
            (b1.hash.clone(), b1),
            (b2.hash.clone(), b2),
            (b3.hash.clone(), b3),
            (a.hash.clone(), a.clone()),
            (b.hash.clone(), b.clone()),
            (join.hash.clone(), join.clone()),
        ]);
        let report = inspect_dormant_native_sibling_fee_trial(
            CHAIN, NS, &g, &join.hash, &corpus, &CADENCE, 0,
        )
        .unwrap();
        assert_eq!(report.accepted.len(), 2);
        assert!(report.skipped.is_empty());
        assert_eq!(
            report.fees_by_block,
            BTreeMap::from([(a.hash.clone(), 1), (b.hash.clone(), 3)])
        );
        assert_eq!(report.total_fees, 4);
        assert_eq!(report.opening_spendable_atoms, r1.amount + r2.amount);
        assert_eq!(report.remaining_spendable_atoms, r1.amount + r2.amount - 4);
        assert_eq!(report.unchanged_pending_reward_atoms, r3.amount);
        assert_eq!(
            report.opening_state_root,
            opening.compute_state_root_v3().unwrap()
        );
        let mut expected = UtxoState::default();
        insert_coin(&mut expected, output(&a_tx)).unwrap();
        insert_coin(&mut expected, output(&b_tx)).unwrap();
        assert_eq!(
            report.ordinary_only_state_root,
            expected.compute_state_root_v3().unwrap()
        );

        // The merge spends an accepted sibling output, before newly mature
        // rewards become available. Independently build its expected state.
        let a_output = output(&a_tx);
        let merge_tx = signed_spend(&key, &a_output.outpoint, a_output.amount);
        let mut merged_state = UtxoState::default();
        insert_coin(&mut merged_state, output(&b_tx)).unwrap();
        let mut merged_output = output(&merge_tx);
        merged_output.height = 5;
        insert_coin(&mut merged_state, merged_output).unwrap();
        insert_coin(&mut merged_state, r3.clone()).unwrap();
        for position in report.hypothetical_reward_positions.iter().take(2) {
            insert_coin(
                &mut merged_state,
                reward(&corpus[&position.block_hash], position.claim_atoms),
            )
            .unwrap();
        }
        let paying_join = mine_with_parents(
            vec![a.hash.clone(), b.hash.clone()],
            5,
            &owner,
            merged_state.compute_state_root_v3().unwrap(),
            vec![merge_tx.clone()],
        );
        let mut paying_corpus = corpus.clone();
        paying_corpus.remove(&join.hash);
        paying_corpus.insert(paying_join.hash.clone(), paying_join.clone());
        let paid = verify_dormant_native_sibling_merge_root(
            CHAIN,
            NS,
            &g,
            &paying_join.hash,
            &paying_corpus,
            &CADENCE,
            0,
        )
        .unwrap();
        assert_eq!(paid.accepted.len(), 3);
        assert_eq!(
            paid.accepted.last(),
            Some(&(paying_join.hash.clone(), merge_tx.txid.clone()))
        );
        assert_eq!(paid.total_fees, 5);
        assert_eq!(paid.fees_by_block[&paying_join.hash], 1);
        assert_eq!(
            paid.hypothetical_reward_positions
                .last()
                .unwrap()
                .accepted_fees_atoms,
            1
        );
        assert_eq!(
            paid.hypothetical_post_maturity_spendable_atoms
                + paid.hypothetical_post_maturity_pending_atoms,
            paid.hypothetical_total_issued_atoms
        );
        // The common reward is still immature for the first sibling: its spend is
        // skipped there. It matures at the end of that position, which this trial
        // does not release in between, so the second sibling fails closed instead.
        let early = signed_spend(&key, &r3.outpoint, r3.amount);
        let mut idle = opening.clone();
        insert_coin(&mut idle, r3.clone()).unwrap();
        let idle = idle.compute_state_root_v3().unwrap();
        let mut outcomes = BTreeSet::new();
        let peers = [(&a, &b, 1), (&b, &a, 3)];
        for (tag, (peer, replaced, fee)) in (0..16).zip(peers.into_iter().cycle()) {
            let miner = format!("pulse1early{tag}");
            let c = mine(
                &a.header.parents[0],
                4,
                &miner,
                idle.clone(),
                vec![early.clone()],
            );
            let parents = vec![peer.hash.clone(), c.hash.clone()];
            let merge = mine_with_parents(parents, 5, &owner, "ab".repeat(32), vec![]);
            let mut corpus = corpus.clone();
            corpus.remove(&replaced.hash);
            corpus.remove(&join.hash);
            corpus.insert(c.hash.clone(), c.clone());
            corpus.insert(merge.hash.clone(), merge.clone());
            let result = inspect_dormant_native_sibling_fee_trial(
                CHAIN,
                NS,
                &g,
                &merge.hash,
                &corpus,
                &CADENCE,
                0,
            );
            outcomes.insert(result.is_ok());
            match result {
                Ok(report) => {
                    assert_eq!(report.skipped, [(c.hash.clone(), early.txid.clone())]);
                    assert_eq!((report.total_fees, report.fees_by_block[&c.hash]), (fee, 0));
                    assert_eq!(report.unchanged_pending_reward_atoms, r3.amount);
                }
                Err(error) => assert!(error.to_string().contains("matured reward not released")),
            }
        }
        assert_eq!(outcomes.len(), 2);
        // A replayed sibling spend, or a common reward that matured between the
        // siblings, must not be silently skipped by a merge with valid PoW.
        for bad_tx in [a_tx.clone(), signed_spend(&key, &r3.outpoint, r3.amount)] {
            let bad_join = mine_with_parents(
                vec![a.hash.clone(), b.hash.clone()],
                5,
                &owner,
                paying_join.header.state_root.clone(),
                vec![bad_tx],
            );
            let mut bad = corpus.clone();
            bad.remove(&join.hash);
            bad.insert(bad_join.hash.clone(), bad_join.clone());
            assert!(inspect_dormant_native_sibling_fee_trial(
                CHAIN,
                NS,
                &g,
                &bad_join.hash,
                &bad,
                &CADENCE,
                0,
            )
            .is_err());
        }

        // A second signed transfer appears in both branches. Both independent
        // inputs must settle exactly once, even when one sibling contains two
        // transfers and the duplicate is first in the other sibling.
        let mut both = UtxoState::default();
        insert_coin(&mut both, output(&a_tx)).unwrap();
        insert_coin(&mut both, output(&b_tx)).unwrap();
        insert_coin(&mut both, r3).unwrap();
        let multi = mine(
            &a.header.parents[0],
            4,
            &owner,
            both.compute_state_root_v3().unwrap(),
            vec![a_tx.clone(), b_tx.clone()],
        );
        let multi_join = mine_with_parents(
            vec![multi.hash.clone(), b.hash.clone()],
            5,
            &owner,
            "ab".repeat(32),
            vec![],
        );
        let mut multi_corpus = corpus;
        multi_corpus.remove(&a.hash);
        multi_corpus.remove(&join.hash);
        multi_corpus.insert(multi.hash.clone(), multi);
        multi_corpus.insert(multi_join.hash.clone(), multi_join.clone());
        let multi_report = inspect_dormant_native_sibling_fee_trial(
            CHAIN,
            NS,
            &g,
            &multi_join.hash,
            &multi_corpus,
            &CADENCE,
            0,
        )
        .unwrap();
        assert_eq!(multi_report.accepted.len(), 2);
        assert_eq!(multi_report.skipped.len(), 1);
        assert_eq!(multi_report.skipped[0].1, b_tx.txid);
        assert_eq!(multi_report.total_fees, 4);
        assert_eq!(
            multi_report.fees_by_block.values().sum::<u64>(),
            multi_report.total_fees
        );
        assert_eq!(
            multi_report.ordinary_only_state_root,
            report.ordinary_only_state_root
        );
    }

    #[test]
    fn sibling_local_dependency_conflicts_propagate_without_loser_fees() {
        let genesis = dormant_native_genesis_envelope_v3_ns(CHAIN, NS).unwrap();
        let g = genesis.hash.clone();
        let key = SigningKey::from_bytes(&[29u8; 32]);
        let owner = address_from_public_key(&hex::encode(key.verifying_key().to_bytes()));
        let mut prefix = UtxoState::default();
        let b1 = mine(
            &g,
            1,
            &owner,
            prefix.compute_state_root_v3().unwrap(),
            vec![],
        );
        let subsidy = subsidy_atoms_for_score(1, &CADENCE).unwrap();
        let r1 = reward(&b1, subsidy);
        insert_coin(&mut prefix, r1.clone()).unwrap();
        let b2 = mine(
            &b1.hash,
            2,
            &owner,
            prefix.compute_state_root_v3().unwrap(),
            vec![],
        );
        let r2 = reward(&b2, subsidy_atoms_for_score(2, &CADENCE).unwrap());
        let output = |tx: &Transaction| Utxo {
            outpoint: OutPoint {
                txid: tx.txid.clone(),
                index: 0,
            },
            address: tx.outputs[0].address.clone(),
            amount: tx.outputs[0].amount,
            coinbase: false,
            height: 3,
        };
        let owned_spend = |coin: &Utxo, nonce: u64| {
            let mut tx = signed_spend(&key, &coin.outpoint, coin.amount);
            tx.nonce = nonce;
            tx.outputs[0].address = owner.clone();
            tx.inputs[0].signature = hex::encode(
                key.sign(&signing_message_v2(&tx, CHAIN).unwrap())
                    .to_bytes(),
            );
            tx.txid = compute_txid_v2(&tx, CHAIN).unwrap();
            tx
        };
        let branch = |nonce| {
            let parent = owned_spend(&r1, nonce);
            let child = owned_spend(&output(&parent), nonce + 1);
            let mut state = UtxoState::default();
            insert_coin(&mut state, output(&child)).unwrap();
            insert_coin(&mut state, r2.clone()).unwrap();
            mine(
                &b2.hash,
                3,
                &owner,
                state.compute_state_root_v3().unwrap(),
                vec![parent, child],
            )
        };
        let a = branch(100);
        let b = branch(200);
        let join = mine_with_parents(
            vec![a.hash.clone(), b.hash.clone()],
            4,
            &owner,
            "ab".repeat(32),
            vec![],
        );
        let corpus = BTreeMap::from([
            (g.clone(), genesis),
            (b1.hash.clone(), b1),
            (b2.hash.clone(), b2),
            (a.hash.clone(), a.clone()),
            (b.hash.clone(), b.clone()),
            (join.hash.clone(), join.clone()),
        ]);
        let parents = inspect_dormant_native_merge_parent_linear_trials(
            CHAIN, NS, &g, &join.hash, &corpus, &CADENCE, 0,
        )
        .unwrap();
        let winner = parents
            .ordered_blocks
            .iter()
            .find(|hash| parents.parent_reports.contains_key(*hash))
            .unwrap();
        let (winning, losing) = if winner == &a.hash {
            (&a, &b)
        } else {
            (&b, &a)
        };
        let report = inspect_dormant_native_sibling_fee_trial(
            CHAIN, NS, &g, &join.hash, &corpus, &CADENCE, 0,
        )
        .unwrap();
        assert_eq!(
            report.accepted,
            winning
                .transactions
                .iter()
                .skip(1)
                .map(|tx| (winning.hash.clone(), tx.txid.clone()))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            report.skipped,
            losing
                .transactions
                .iter()
                .skip(1)
                .map(|tx| (losing.hash.clone(), tx.txid.clone()))
                .collect::<Vec<_>>()
        );
        assert_eq!(report.total_fees, 2);
        assert_eq!(report.fees_by_block[&winning.hash], 2);
        assert_eq!(report.fees_by_block[&losing.hash], 0);
        let mut expected = UtxoState::default();
        insert_coin(&mut expected, output(&winning.transactions[2])).unwrap();
        assert_eq!(
            report.ordinary_only_state_root,
            expected.compute_state_root_v3().unwrap()
        );
        insert_coin(&mut expected, r2).unwrap();
        insert_coin(
            &mut expected,
            reward(winning, subsidy_atoms_for_score(3, &CADENCE).unwrap() + 2),
        )
        .unwrap();
        insert_coin(
            &mut expected,
            reward(losing, subsidy_atoms_for_score(4, &CADENCE).unwrap()),
        )
        .unwrap();
        let bound = mine_with_parents(
            vec![a.hash.clone(), b.hash.clone()],
            4,
            &owner,
            expected.compute_state_root_v3().unwrap(),
            vec![],
        );
        let mut bound_corpus = corpus.clone();
        bound_corpus.remove(&join.hash);
        bound_corpus.insert(bound.hash.clone(), bound.clone());
        let verified = verify_dormant_native_sibling_merge_root(
            CHAIN,
            NS,
            &g,
            &bound.hash,
            &bound_corpus,
            &CADENCE,
            0,
        )
        .unwrap();
        assert_eq!(verified.total_fees, 2);
        assert_eq!(
            verified.hypothetical_post_maturity_spendable_atoms
                + verified.hypothetical_post_maturity_pending_atoms,
            verified.hypothetical_total_issued_atoms
        );
        // Independently construct a second diamond that spends the first
        // merge's winning ordinary output. Both branches are valid alone.
        let prior_output = output(&winning.transactions[2]);
        let second_output = |tx: &Transaction| {
            let mut coin = output(tx);
            coin.height = 5;
            coin
        };
        let mut second_opening = UtxoState::default();
        for coin in expected.utxos.values() {
            if coin.outpoint != prior_output.outpoint {
                insert_coin(&mut second_opening, coin.clone()).unwrap();
            }
        }
        insert_coin(
            &mut second_opening,
            reward(&bound, subsidy_atoms_for_score(5, &CADENCE).unwrap()),
        )
        .unwrap();
        let second_branch = |nonce| {
            let tx = owned_spend(&prior_output, nonce);
            let mut state = second_opening.clone();
            insert_coin(&mut state, second_output(&tx)).unwrap();
            mine(
                &bound.hash,
                5,
                &owner,
                state.compute_state_root_v3().unwrap(),
                vec![tx],
            )
        };
        let c = second_branch(400);
        let d = second_branch(500);
        let provisional = mine_with_parents(
            vec![c.hash.clone(), d.hash.clone()],
            6,
            &owner,
            "cd".repeat(32),
            vec![],
        );
        let mut nested = bound_corpus.clone();
        for block in [&c, &d, &provisional] {
            nested.insert(block.hash.clone(), block.clone());
        }
        let headers = nested
            .iter()
            .map(|(hash, body)| (hash.clone(), body.header.clone()))
            .collect();
        let order = derive_dormant_native_gd08_order_from_ghostdag_trial(
            CHAIN,
            NS,
            &g,
            &provisional.hash,
            &headers,
            0,
        )
        .unwrap();
        let first = order
            .ordered
            .iter()
            .find(|hash| *hash == &c.hash || *hash == &d.hash)
            .unwrap();
        let (second_winner, second_loser) = if first == &c.hash { (&c, &d) } else { (&d, &c) };
        let mut second_expected = second_opening;
        insert_coin(
            &mut second_expected,
            second_output(&second_winner.transactions[1]),
        )
        .unwrap();
        insert_coin(
            &mut second_expected,
            reward(
                second_winner,
                subsidy_atoms_for_score(6, &CADENCE).unwrap() + 1,
            ),
        )
        .unwrap();
        insert_coin(
            &mut second_expected,
            reward(second_loser, subsidy_atoms_for_score(7, &CADENCE).unwrap()),
        )
        .unwrap();
        let second_bound = mine_with_parents(
            vec![c.hash.clone(), d.hash.clone()],
            6,
            &owner,
            second_expected.compute_state_root_v3().unwrap(),
            vec![],
        );
        let error = verify_dormant_native_two_sibling_merges(
            CHAIN,
            NS,
            &g,
            &provisional.hash,
            &nested,
            &CADENCE,
            0,
        )
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("second merge state root mismatch"));
        nested.remove(&provisional.hash);
        nested.insert(second_bound.hash.clone(), second_bound.clone());
        let (first_report, second_report) = verify_dormant_native_two_sibling_merges(
            CHAIN,
            NS,
            &g,
            &second_bound.hash,
            &nested,
            &CADENCE,
            0,
        )
        .unwrap();
        assert_eq!(first_report, verified);
        assert_eq!(
            second_report.accepted,
            vec![(
                second_winner.hash.clone(),
                second_winner.transactions[1].txid.clone()
            )]
        );
        assert_eq!(
            second_report.skipped,
            vec![(
                second_loser.hash.clone(),
                second_loser.transactions[1].txid.clone()
            )]
        );
        assert_eq!(second_report.total_fees, 1);
        assert_eq!(second_report.fees_by_block[&second_loser.hash], 0);
        assert_eq!(
            second_report.hypothetical_post_maturity_state_root,
            second_expected.compute_state_root_v3().unwrap()
        );
        assert_eq!(
            second_report.hypothetical_total_issued_atoms,
            total_supply_atoms_for_score(8, &CADENCE).unwrap()
        );
        assert_eq!(
            second_report.hypothetical_post_maturity_spendable_atoms
                + second_report.hypothetical_post_maturity_pending_atoms,
            second_report.hypothetical_total_issued_atoms
        );
        // A third diamond spends the second winner, using independently
        // constructed roots and the prior merge's newly matured reward.
        let prior = second_output(&second_winner.transactions[1]);
        let mut third_opening = UtxoState::default();
        for coin in second_expected.utxos.values() {
            if coin.outpoint != prior.outpoint {
                insert_coin(&mut third_opening, coin.clone()).unwrap();
            }
        }
        insert_coin(
            &mut third_opening,
            reward(&second_bound, subsidy_atoms_for_score(8, &CADENCE).unwrap()),
        )
        .unwrap();
        let third_output = |tx: &Transaction| {
            let mut coin = output(tx);
            coin.height = 7;
            coin
        };
        let third_branch = |nonce| {
            let tx = owned_spend(&prior, nonce);
            let mut state = third_opening.clone();
            insert_coin(&mut state, third_output(&tx)).unwrap();
            mine(
                &second_bound.hash,
                7,
                &owner,
                state.compute_state_root_v3().unwrap(),
                vec![tx],
            )
        };
        let e = third_branch(600);
        let f = third_branch(700);
        let provisional_third = mine_with_parents(
            vec![e.hash.clone(), f.hash.clone()],
            8,
            &owner,
            "12".repeat(32),
            vec![],
        );
        let mut triple = nested.clone();
        for block in [&e, &f, &provisional_third] {
            triple.insert(block.hash.clone(), block.clone());
        }
        let headers = triple
            .iter()
            .map(|(hash, body)| (hash.clone(), body.header.clone()))
            .collect();
        let order = derive_dormant_native_gd08_order_from_ghostdag_trial(
            CHAIN,
            NS,
            &g,
            &provisional_third.hash,
            &headers,
            0,
        )
        .unwrap();
        let third_first = order
            .ordered
            .iter()
            .find(|hash| *hash == &e.hash || *hash == &f.hash)
            .unwrap();
        let (third_winner, third_loser) = if third_first == &e.hash {
            (&e, &f)
        } else {
            (&f, &e)
        };
        let mut third_expected = third_opening;
        insert_coin(
            &mut third_expected,
            third_output(&third_winner.transactions[1]),
        )
        .unwrap();
        insert_coin(
            &mut third_expected,
            reward(
                third_winner,
                subsidy_atoms_for_score(9, &CADENCE).unwrap() + 1,
            ),
        )
        .unwrap();
        insert_coin(
            &mut third_expected,
            reward(third_loser, subsidy_atoms_for_score(10, &CADENCE).unwrap()),
        )
        .unwrap();
        let third_bound = mine_with_parents(
            vec![e.hash.clone(), f.hash.clone()],
            8,
            &owner,
            third_expected.compute_state_root_v3().unwrap(),
            vec![],
        );
        let err = verify_dormant_native_sibling_merge_sequence(
            CHAIN,
            NS,
            &g,
            &provisional_third.hash,
            &triple,
            &CADENCE,
            0,
            3,
        )
        .unwrap_err();
        assert!(err.to_string().contains("later merge state root mismatch"));
        triple.remove(&provisional_third.hash);
        triple.insert(third_bound.hash.clone(), third_bound.clone());
        let stages = verify_dormant_native_sibling_merge_sequence(
            CHAIN,
            NS,
            &g,
            &third_bound.hash,
            &triple,
            &CADENCE,
            0,
            3,
        )
        .unwrap();
        assert_eq!(stages.len(), 3);
        assert_eq!(stages[0], first_report);
        assert_eq!(stages[1], second_report);
        assert_eq!(
            stages[2].accepted,
            vec![(
                third_winner.hash.clone(),
                third_winner.transactions[1].txid.clone()
            )]
        );
        assert_eq!(
            stages[2].skipped,
            vec![(
                third_loser.hash.clone(),
                third_loser.transactions[1].txid.clone()
            )]
        );
        assert_eq!(stages[2].total_fees, 1);
        assert_eq!(stages[2].fees_by_block[&third_loser.hash], 0);
        assert_eq!(
            stages[2].hypothetical_post_maturity_state_root,
            third_expected.compute_state_root_v3().unwrap()
        );
        assert_eq!(
            stages[2].hypothetical_total_issued_atoms,
            total_supply_atoms_for_score(11, &CADENCE).unwrap()
        );
        assert_eq!(
            stages[2].hypothetical_post_maturity_spendable_atoms
                + stages[2].hypothetical_post_maturity_pending_atoms,
            stages[2].hypothetical_total_issued_atoms
        );
        for count in [0, 1, 2, 4, MAX_DORMANT_SIBLING_MERGE_STAGES + 1] {
            assert!(verify_dormant_native_sibling_merge_sequence(
                CHAIN,
                NS,
                &g,
                &third_bound.hash,
                &triple,
                &CADENCE,
                0,
                count,
            )
            .is_err());
        }

        // Add an authenticated signed linear bridge between diamonds two
        // and three, then spend its accepted output in competing siblings.
        let bridge_tx = owned_spend(&prior, 800);
        let mut bridge_state = second_expected.clone();
        bridge_state.utxos.remove(&prior.outpoint).unwrap();
        bridge_state.address_index.clear();
        // Rebuild the index independently after removing the spent output.
        for coin in bridge_state.utxos.values() {
            bridge_state
                .address_index
                .entry(coin.address.clone())
                .or_default()
                .push(coin.outpoint.clone());
        }
        let mut bridge_coin = output(&bridge_tx);
        bridge_coin.height = 7;
        insert_coin(&mut bridge_state, bridge_coin.clone()).unwrap();
        insert_coin(
            &mut bridge_state,
            reward(&second_bound, subsidy_atoms_for_score(8, &CADENCE).unwrap()),
        )
        .unwrap();
        let bridge = mine(
            &second_bound.hash,
            7,
            &owner,
            bridge_state.compute_state_root_v3().unwrap(),
            vec![bridge_tx],
        );
        let mut bridged_opening = bridge_state;
        bridged_opening.utxos.remove(&bridge_coin.outpoint).unwrap();
        bridged_opening.address_index.clear();
        for coin in bridged_opening.utxos.values() {
            bridged_opening
                .address_index
                .entry(coin.address.clone())
                .or_default()
                .push(coin.outpoint.clone());
        }
        insert_coin(
            &mut bridged_opening,
            reward(&bridge, subsidy_atoms_for_score(9, &CADENCE).unwrap() + 1),
        )
        .unwrap();
        let bridged_output = |tx: &Transaction| {
            let mut coin = output(tx);
            coin.height = 8;
            coin
        };
        let bridged_branch = |nonce| {
            let tx = owned_spend(&bridge_coin, nonce);
            let mut state = bridged_opening.clone();
            insert_coin(&mut state, bridged_output(&tx)).unwrap();
            mine(
                &bridge.hash,
                8,
                &owner,
                state.compute_state_root_v3().unwrap(),
                vec![tx],
            )
        };
        let h = bridged_branch(900);
        let i = bridged_branch(901);
        let provisional = mine_with_parents(
            vec![h.hash.clone(), i.hash.clone()],
            9,
            &owner,
            "34".repeat(32),
            vec![],
        );
        let mut bridged = nested.clone();
        for block in [&bridge, &h, &i, &provisional] {
            bridged.insert(block.hash.clone(), block.clone());
        }
        let headers = bridged
            .iter()
            .map(|(hash, body)| (hash.clone(), body.header.clone()))
            .collect();
        let order = derive_dormant_native_gd08_order_from_ghostdag_trial(
            CHAIN,
            NS,
            &g,
            &provisional.hash,
            &headers,
            0,
        )
        .unwrap();
        let first = order
            .ordered
            .iter()
            .find(|hash| *hash == &h.hash || *hash == &i.hash)
            .unwrap();
        let (winner, loser) = if first == &h.hash { (&h, &i) } else { (&i, &h) };
        let mut bridged_expected = bridged_opening;
        insert_coin(
            &mut bridged_expected,
            bridged_output(&winner.transactions[1]),
        )
        .unwrap();
        insert_coin(
            &mut bridged_expected,
            reward(winner, subsidy_atoms_for_score(10, &CADENCE).unwrap() + 1),
        )
        .unwrap();
        insert_coin(
            &mut bridged_expected,
            reward(loser, subsidy_atoms_for_score(11, &CADENCE).unwrap()),
        )
        .unwrap();
        let final_join = mine_with_parents(
            vec![h.hash.clone(), i.hash.clone()],
            9,
            &owner,
            bridged_expected.compute_state_root_v3().unwrap(),
            vec![],
        );
        bridged.remove(&provisional.hash);
        bridged.insert(final_join.hash.clone(), final_join.clone());
        let policy = DormantNativeEconomicSchedulePolicyV3 {
            trial_k: 0,
            ordinal_policy: DormantNativeEconomicOrdinalPolicyV3::AllOrderedBlocks,
        };
        let reports = verify_dormant_native_sibling_merges_with_linear_bridges(
            CHAIN,
            NS,
            &g,
            &final_join.hash,
            &bridged,
            &CADENCE,
            policy,
            3,
        )
        .unwrap();
        assert_eq!(reports[0], first_report);
        assert_eq!(reports[1], second_report);
        assert_eq!(reports[2].opening_state_root, bridge.header.state_root);
        assert_eq!(reports[2].total_fees, 1);
        assert_eq!(
            reports[2].accepted,
            vec![(winner.hash.clone(), winner.transactions[1].txid.clone())]
        );
        assert_eq!(
            reports[2].skipped,
            vec![(loser.hash.clone(), loser.transactions[1].txid.clone())]
        );
        assert_eq!(
            reports[2].hypothetical_post_maturity_state_root,
            bridged_expected.compute_state_root_v3().unwrap()
        );
        assert_eq!(
            reports[2].hypothetical_total_issued_atoms,
            total_supply_atoms_for_score(12, &CADENCE).unwrap()
        );
        assert_eq!(
            reports[2].hypothetical_post_maturity_spendable_atoms
                + reports[2].hypothetical_post_maturity_pending_atoms,
            reports[2].hypothetical_total_issued_atoms
        );
        assert!(verify_dormant_native_sibling_merge_sequence_with_policy(
            CHAIN,
            NS,
            &g,
            &final_join.hash,
            &bridged,
            &CADENCE,
            policy,
            3,
        )
        .is_err());
        let commitment = inspect_dormant_native_sibling_sequence_monetary_commitment(
            CHAIN,
            NS,
            &g,
            &final_join.hash,
            &bridged,
            &CADENCE,
            policy,
            3,
        )
        .unwrap();
        assert_eq!(commitment.len(), 64);
        assert_eq!(
            inspect_dormant_native_sibling_sequence_monetary_commitment(
                CHAIN,
                NS,
                &g,
                &final_join.hash,
                &bridged,
                &CADENCE,
                policy,
                3,
            )
            .unwrap(),
            commitment
        );
        assert!(inspect_dormant_native_sibling_sequence_monetary_commitment(
            CHAIN,
            NS,
            &g,
            &final_join.hash,
            &bridged,
            &CADENCE,
            policy,
            2,
        )
        .is_err());
        // Continue after the last merge by spending its winning ordinary
        // output. Independently construct the new root and matured claim.
        let prior = bridged_output(&winner.transactions[1]);
        let tx = owned_spend(&prior, 902);
        let mut continued_state = UtxoState::default();
        for coin in bridged_expected.utxos.values() {
            if coin.outpoint != prior.outpoint {
                insert_coin(&mut continued_state, coin.clone()).unwrap();
            }
        }
        let mut coin = output(&tx);
        coin.height = 10;
        insert_coin(&mut continued_state, coin).unwrap();
        insert_coin(
            &mut continued_state,
            reward(&final_join, subsidy_atoms_for_score(12, &CADENCE).unwrap()),
        )
        .unwrap();
        let continued = mine(
            &final_join.hash,
            10,
            &owner,
            continued_state.compute_state_root_v3().unwrap(),
            vec![tx.clone()],
        );
        let mut extended = bridged.clone();
        extended.insert(continued.hash.clone(), continued.clone());
        let next_commitment = inspect_dormant_native_sibling_sequence_monetary_commitment(
            CHAIN,
            NS,
            &g,
            &continued.hash,
            &extended,
            &CADENCE,
            policy,
            3,
        )
        .unwrap();
        assert_ne!(next_commitment, commitment);
        let (continued_reports, replay) = replay_dormant_sibling_merge_sequence(
            CHAIN,
            NS,
            &g,
            &continued.hash,
            &extended,
            &CADENCE,
            policy,
            3,
            true,
            true,
            2,
        )
        .unwrap();
        assert_eq!(continued_reports, reports);
        assert_eq!(replay.report.monetary_score, 13);
        assert_eq!(
            replay.report.total_subsidy_atoms,
            total_supply_atoms_for_score(13, &CADENCE).unwrap()
        );
        assert_eq!(
            replay.report.state_root,
            continued_state.compute_state_root_v3().unwrap()
        );
        assert_eq!(
            replay.report.spendable_atoms + replay.report.pending_reward_atoms,
            replay.report.total_subsidy_atoms
        );
        assert!(verify_dormant_native_sibling_merges_with_linear_bridges(
            CHAIN,
            NS,
            &g,
            &continued.hash,
            &extended,
            &CADENCE,
            policy,
            3,
        )
        .is_err());
        let bad = mine(&final_join.hash, 10, &owner, "ef".repeat(32), vec![tx]);
        extended.remove(&continued.hash);
        extended.insert(bad.hash.clone(), bad.clone());
        assert!(inspect_dormant_native_sibling_sequence_monetary_commitment(
            CHAIN, NS, &g, &bad.hash, &extended, &CADENCE, policy, 3,
        )
        .is_err());
        // Missing bridge ancestry must fail before any state is returned.
        let mut incomplete = bridged.clone();
        incomplete.remove(&bridge.hash);
        assert!(inspect_dormant_native_sibling_sequence_monetary_commitment(
            CHAIN,
            NS,
            &g,
            &final_join.hash,
            &incomplete,
            &CADENCE,
            policy,
            3,
        )
        .is_err());
        assert!(verify_dormant_native_sibling_merges_with_linear_bridges(
            CHAIN,
            NS,
            &g,
            &final_join.hash,
            &incomplete,
            &CADENCE,
            policy,
            3,
        )
        .is_err());

        // A genuine PoW-valid second parent with a false root cannot be
        // rescued by a plausible final merge commitment.
        let wrong_parent = mine(
            &bound.hash,
            5,
            &owner,
            "ef".repeat(32),
            c.transactions[1..].to_vec(),
        );
        let wrong_merge = mine_with_parents(
            vec![wrong_parent.hash.clone(), d.hash.clone()],
            6,
            &owner,
            second_bound.header.state_root,
            vec![],
        );
        nested.remove(&c.hash);
        nested.remove(&second_bound.hash);
        nested.insert(wrong_parent.hash.clone(), wrong_parent);
        nested.insert(wrong_merge.hash.clone(), wrong_merge.clone());
        assert!(verify_dormant_native_two_sibling_merges(
            CHAIN,
            NS,
            &g,
            &wrong_merge.hash,
            &nested,
            &CADENCE,
            0,
        )
        .is_err());

        let bad_tx = owned_spend(&output(&losing.transactions[2]), 300);
        let bad = mine_with_parents(
            vec![a.hash.clone(), b.hash.clone()],
            4,
            &owner,
            bound.header.state_root,
            vec![bad_tx],
        );
        let mut bad_corpus = corpus;
        bad_corpus.remove(&join.hash);
        bad_corpus.insert(bad.hash.clone(), bad.clone());
        assert!(inspect_dormant_native_sibling_fee_trial(
            CHAIN,
            NS,
            &g,
            &bad.hash,
            &bad_corpus,
            &CADENCE,
            0,
        )
        .is_err());
    }

    #[test]
    fn wide_sibling_stages_preserve_signed_winner_and_supply() {
        let genesis = dormant_native_genesis_envelope_v3_ns(CHAIN, NS).unwrap();
        let g = genesis.hash.clone();
        let key = SigningKey::from_bytes(&[39u8; 32]);
        let owner = address_from_public_key(&hex::encode(key.verifying_key().to_bytes()));
        let mut expected = UtxoState::default();
        let b1 = mine(
            &g,
            1,
            &owner,
            expected.compute_state_root_v3().unwrap(),
            vec![],
        );
        let mut input = reward(&b1, subsidy_atoms_for_score(1, &CADENCE).unwrap());
        insert_coin(&mut expected, input.clone()).unwrap();
        let b2 = mine(
            &b1.hash,
            2,
            &owner,
            expected.compute_state_root_v3().unwrap(),
            vec![],
        );
        let mut common = b2.clone();
        let mut corpus = BTreeMap::from([
            (g.clone(), genesis),
            (b1.hash.clone(), b1),
            (b2.hash.clone(), b2),
        ]);
        let policy = DormantNativeEconomicSchedulePolicyV3 {
            trial_k: 0,
            ordinal_policy: DormantNativeEconomicOrdinalPolicyV3::SelectedAndBlueOnly,
        };
        let mut score = 2;
        for (stage, width) in [(1usize, 3usize), (2, 8)] {
            let height = common.header.height + 1;
            let mut opening = UtxoState::default();
            for coin in expected.utxos.values() {
                if coin.outpoint != input.outpoint {
                    insert_coin(&mut opening, coin.clone()).unwrap();
                }
            }
            insert_coin(
                &mut opening,
                reward(&common, subsidy_atoms_for_score(score, &CADENCE).unwrap()),
            )
            .unwrap();
            let output = |tx: &Transaction| Utxo {
                outpoint: OutPoint {
                    txid: tx.txid.clone(),
                    index: 0,
                },
                address: tx.outputs[0].address.clone(),
                amount: tx.outputs[0].amount,
                coinbase: false,
                height,
            };
            let mut siblings = BTreeMap::new();
            for i in 0..width {
                let mut tx = signed_spend(&key, &input.outpoint, input.amount);
                tx.nonce = (stage * 100 + i) as u64;
                tx.outputs[0].address = owner.clone();
                tx.inputs[0].signature = hex::encode(
                    key.sign(&signing_message_v2(&tx, CHAIN).unwrap())
                        .to_bytes(),
                );
                tx.txid = compute_txid_v2(&tx, CHAIN).unwrap();
                let mut branch = opening.clone();
                insert_coin(&mut branch, output(&tx)).unwrap();
                let body = mine(
                    &common.hash,
                    height,
                    &owner,
                    branch.compute_state_root_v3().unwrap(),
                    vec![tx],
                );
                assert!(siblings.insert(body.hash.clone(), body).is_none());
            }
            // Equal work/score/height: smallest canonical hash wins at K=0.
            let (winner_hash, winner) = siblings.first_key_value().unwrap();
            input = output(&winner.transactions[1]);
            expected = opening;
            insert_coin(&mut expected, input.clone()).unwrap();
            insert_coin(
                &mut expected,
                reward(
                    winner,
                    subsidy_atoms_for_score(score + 1, &CADENCE).unwrap() + 1,
                ),
            )
            .unwrap();
            let merge = mine_with_parents(
                siblings.keys().cloned().collect(),
                height + 1,
                &owner,
                expected.compute_state_root_v3().unwrap(),
                vec![],
            );
            let winner_hash = winner_hash.clone();
            corpus.extend(siblings);
            corpus.insert(merge.hash.clone(), merge.clone());
            let (reports, replay) = replay_dormant_sibling_merge_sequence(
                CHAIN,
                NS,
                &g,
                &merge.hash,
                &corpus,
                &CADENCE,
                policy,
                stage,
                true,
                true,
                MAX_TRIAL_MERGE_PARENTS,
            )
            .unwrap();
            let report = reports.last().unwrap();
            assert_eq!(reports.len(), stage);
            assert_eq!(
                report.accepted,
                vec![(winner_hash, input.outpoint.txid.clone())]
            );
            assert_eq!(report.excluded_by_policy.len(), width - 1);
            assert!(report.skipped.is_empty());
            assert_eq!(report.total_fees, 1);
            score += 2;
            assert_eq!(replay.report.monetary_score, score);
            assert_eq!(replay.report.state_root, merge.header.state_root);
            assert_eq!(
                replay.report.spendable_atoms + replay.report.pending_reward_atoms,
                total_supply_atoms_for_score(score, &CADENCE).unwrap()
            );
            assert!(inspect_dormant_native_sibling_sequence_monetary_commitment(
                CHAIN,
                NS,
                &g,
                &merge.hash,
                &corpus,
                &CADENCE,
                policy,
                stage,
            )
            .is_ok());
            assert!(verify_dormant_native_sibling_merges_with_linear_bridges(
                CHAIN,
                NS,
                &g,
                &merge.hash,
                &corpus,
                &CADENCE,
                policy,
                stage,
            )
            .is_err());
            common = merge;
        }
    }

    #[test]
    fn competing_parent_spends_are_branch_local_and_bad_parent_roots_fail() {
        let genesis = dormant_native_genesis_envelope_v3_ns(CHAIN, NS).unwrap();
        let g = genesis.hash.clone();
        let key = SigningKey::from_bytes(&[19u8; 32]);
        let owner = address_from_public_key(&hex::encode(key.verifying_key().to_bytes()));
        let mut expected = UtxoState::default();
        let b1 = mine(
            &g,
            1,
            &owner,
            expected.compute_state_root_v3().unwrap(),
            vec![],
        );
        let subsidy = subsidy_atoms_for_score(1, &CADENCE).unwrap();
        let r1 = reward(&b1, subsidy);
        insert_coin(&mut expected, r1.clone()).unwrap();
        let b2 = mine(
            &b1.hash,
            2,
            &owner,
            expected.compute_state_root_v3().unwrap(),
            vec![],
        );
        let spend_a = signed_spend(&key, &r1.outpoint, subsidy);
        let mut spend_b = spend_a.clone();
        spend_b.nonce += 1;
        spend_b.outputs[0].address = "pulse1otherrecipient".into();
        spend_b.inputs[0].signature = hex::encode(
            key.sign(&signing_message_v2(&spend_b, CHAIN).unwrap())
                .to_bytes(),
        );
        spend_b.txid = compute_txid_v2(&spend_b, CHAIN).unwrap();
        let branch_root = |tx: &Transaction| {
            let mut state = UtxoState::default();
            insert_coin(
                &mut state,
                Utxo {
                    outpoint: OutPoint {
                        txid: tx.txid.clone(),
                        index: 0,
                    },
                    address: tx.outputs[0].address.clone(),
                    amount: tx.outputs[0].amount,
                    coinbase: false,
                    height: 3,
                },
            )
            .unwrap();
            insert_coin(
                &mut state,
                reward(&b2, subsidy_atoms_for_score(2, &CADENCE).unwrap()),
            )
            .unwrap();
            state.compute_state_root_v3().unwrap()
        };
        let a = mine(
            &b2.hash,
            3,
            &owner,
            branch_root(&spend_a),
            vec![spend_a.clone()],
        );
        let b = mine(
            &b2.hash,
            3,
            &owner,
            branch_root(&spend_b),
            vec![spend_b.clone()],
        );
        // Deliberately arbitrary merge root: this API verifies parents only.
        let join = mine_with_parents(
            vec![a.hash.clone(), b.hash.clone()],
            4,
            &owner,
            "ab".repeat(32),
            vec![],
        );
        let corpus = BTreeMap::from([
            (g.clone(), genesis),
            (b1.hash.clone(), b1),
            (b2.hash.clone(), b2.clone()),
            (a.hash.clone(), a.clone()),
            (b.hash.clone(), b.clone()),
            (join.hash.clone(), join.clone()),
        ]);
        let headers = corpus
            .iter()
            .map(|(hash, body)| (hash.clone(), body.header.clone()))
            .collect();
        let schedule = |policy| {
            inspect_dormant_native_economic_schedule(
                CHAIN,
                NS,
                &g,
                &join.hash,
                &headers,
                &CADENCE,
                DormantNativeEconomicSchedulePolicyV3 {
                    trial_k: 0,
                    ordinal_policy: policy,
                },
            )
            .unwrap()
        };
        let all = schedule(DormantNativeEconomicOrdinalPolicyV3::AllOrderedBlocks);
        let blue = schedule(DormantNativeEconomicOrdinalPolicyV3::SelectedAndBlueOnly);
        assert_eq!(all.order_digest, blue.order_digest);
        assert_eq!(all.cadence_fingerprint, blue.cadence_fingerprint);
        assert_eq!(all.final_economic_score, 5);
        assert_eq!(blue.final_economic_score, 4);
        assert_eq!(
            all.total_scheduled_subsidy_atoms,
            total_supply_atoms_for_score(5, &CADENCE).unwrap()
        );
        assert_eq!(
            blue.total_scheduled_subsidy_atoms,
            total_supply_atoms_for_score(4, &CADENCE).unwrap()
        );
        let excluded: Vec<_> = blue
            .positions
            .iter()
            .filter(|position| position.economic_score.is_none())
            .collect();
        assert_eq!(excluded.len(), 1);
        assert_eq!(excluded[0].scheduled_subsidy_atoms, 0);
        assert!(excluded[0].block_hash == a.hash || excluded[0].block_hash == b.hash);
        assert_eq!(blue.positions.last().unwrap().economic_score, Some(4));
        let red_hash = &excluded[0].block_hash;
        let eligible = if red_hash == &a.hash { &b } else { &a };
        let blue_fees = inspect_dormant_native_sibling_fee_trial_with_policy(
            CHAIN,
            NS,
            &g,
            &join.hash,
            &corpus,
            &CADENCE,
            DormantNativeEconomicSchedulePolicyV3 {
                trial_k: 0,
                ordinal_policy: DormantNativeEconomicOrdinalPolicyV3::SelectedAndBlueOnly,
            },
        )
        .unwrap();
        assert_eq!(blue_fees.order_digest, blue.order_digest);
        assert_eq!(
            blue_fees.accepted,
            vec![(eligible.hash.clone(), eligible.transactions[1].txid.clone())]
        );
        assert!(blue_fees.skipped.is_empty());
        assert_eq!(
            blue_fees.excluded_by_policy,
            vec![(
                red_hash.clone(),
                corpus[red_hash].transactions[1].txid.clone()
            )]
        );
        assert_eq!(blue_fees.fees_by_block[red_hash], 0);
        assert_eq!(blue_fees.total_fees, 1);
        assert_eq!(blue_fees.hypothetical_reward_positions.len(), 2);
        assert_eq!(
            blue_fees.hypothetical_reward_positions[0].block_hash,
            eligible.hash
        );
        assert_eq!(
            blue_fees.hypothetical_total_issued_atoms,
            blue.total_scheduled_subsidy_atoms
        );
        assert_eq!(
            blue_fees.hypothetical_post_maturity_pending_atoms,
            subsidy_atoms_for_score(4, &CADENCE).unwrap()
        );
        assert_eq!(
            blue_fees.hypothetical_post_maturity_spendable_atoms,
            total_supply_atoms_for_score(3, &CADENCE).unwrap()
        );
        // The eligible sibling's branch root already includes the common
        // pending reward; only its own reward plus fee matures at the join.
        let mut blue_expected = UtxoState::default();
        let accepted = &eligible.transactions[1];
        insert_coin(
            &mut blue_expected,
            Utxo {
                outpoint: OutPoint {
                    txid: accepted.txid.clone(),
                    index: 0,
                },
                address: accepted.outputs[0].address.clone(),
                amount: accepted.outputs[0].amount,
                coinbase: false,
                height: 3,
            },
        )
        .unwrap();
        insert_coin(
            &mut blue_expected,
            reward(&b2, subsidy_atoms_for_score(2, &CADENCE).unwrap()),
        )
        .unwrap();
        insert_coin(
            &mut blue_expected,
            reward(eligible, subsidy_atoms_for_score(3, &CADENCE).unwrap() + 1),
        )
        .unwrap();
        assert_eq!(
            blue_fees.hypothetical_post_maturity_state_root,
            blue_expected.compute_state_root_v3().unwrap()
        );

        let report = inspect_dormant_native_merge_parent_linear_trials(
            CHAIN, NS, &g, &join.hash, &corpus, &CADENCE, 0,
        )
        .unwrap();
        assert_eq!(report.candidate_hash, join.hash);
        assert_eq!(report.parent_reports.len(), 2);
        assert_eq!(
            report.competing_spends,
            BTreeMap::from([(
                r1.outpoint.clone(),
                BTreeSet::from([spend_a.txid.clone(), spend_b.txid.clone()]),
            )])
        );
        for parent in [&a, &b] {
            let branch = &report.parent_reports[&parent.hash];
            assert_eq!(branch.applied_transfers, 1);
            assert_eq!(branch.state_root, parent.header.state_root);
            assert_eq!(
                branch.total_subsidy_atoms,
                branch.spendable_atoms + branch.pending_reward_atoms
            );
        }
        let fees = inspect_dormant_native_sibling_fee_trial(
            CHAIN, NS, &g, &join.hash, &corpus, &CADENCE, 0,
        )
        .unwrap();
        let first = report
            .ordered_blocks
            .iter()
            .find(|hash| report.parent_reports.contains_key(*hash))
            .unwrap();
        assert_eq!(fees.accepted.len(), 1);
        assert_eq!(&fees.accepted[0].0, first);
        assert_eq!(fees.accepted[0].1, corpus[first].transactions[1].txid);
        assert_eq!(fees.skipped.len(), 1);
        assert_eq!(fees.total_fees, 1);
        assert_eq!(fees.opening_state_root, b2.header.state_root);
        assert_eq!(fees.opening_spendable_atoms, subsidy);
        assert_eq!(fees.remaining_spendable_atoms, subsidy - 1);
        assert_eq!(
            fees.unchanged_pending_reward_atoms,
            subsidy_atoms_for_score(2, &CADENCE).unwrap()
        );
        let winner = &corpus[first].transactions[1];
        let mut ordinary = UtxoState::default();
        insert_coin(
            &mut ordinary,
            Utxo {
                outpoint: OutPoint {
                    txid: winner.txid.clone(),
                    index: 0,
                },
                address: winner.outputs[0].address.clone(),
                amount: subsidy - 1,
                coinbase: false,
                height: 3,
            },
        )
        .unwrap();
        assert_eq!(
            fees.ordinary_only_state_root,
            ordinary.compute_state_root_v3().unwrap()
        );
        assert_eq!(fees.fees_by_block[first], 1);
        assert_eq!(fees.fees_by_block[&fees.skipped[0].0], 0);
        assert_eq!(fees.order_digest, report.order_digest);
        let positions = &fees.hypothetical_reward_positions;
        assert_eq!(positions.len(), 3);
        assert_eq!(positions[0].block_hash, *first);
        assert_eq!(positions[0].accepted_fees_atoms, 1);
        assert_eq!(positions[1].block_hash, fees.skipped[0].0);
        assert_eq!(positions[1].accepted_fees_atoms, 0);
        assert_eq!(positions[2].block_hash, join.hash);
        assert_eq!(positions[2].accepted_fees_atoms, 0);
        for (position, score) in positions.iter().zip(3..=5) {
            let claim = &corpus[&position.block_hash].transactions[0];
            assert_eq!(position.score, score);
            assert_eq!(position.beneficiary, claim.outputs[0].address);
            assert_eq!(
                position.outpoint,
                settlement_outpoint_v3(CHAIN, &position.block_hash, &claim.txid)
            );
            assert_eq!(
                position.subsidy_atoms,
                subsidy_atoms_for_score(score, &CADENCE).unwrap()
            );
            assert_eq!(
                position.claim_atoms,
                position.subsidy_atoms + position.accepted_fees_atoms
            );
            assert_eq!(position.economic_maturity_at_candidate, score < 5);
        }
        assert_eq!(
            fees.hypothetical_total_issued_atoms,
            total_supply_atoms_for_score(5, &CADENCE).unwrap()
        );
        assert_eq!(
            fees.remaining_spendable_atoms + fees.hypothetical_reward_reserve_before_maturity_atoms,
            fees.hypothetical_total_issued_atoms
        );
        // The common prefix has one pending reward, then both siblings
        // mature at the merge's trial score. The merge's own claim remains
        // pending. Construct expected mature coins independently.
        let mut projected = ordinary;
        insert_coin(
            &mut projected,
            reward(&b2, subsidy_atoms_for_score(2, &CADENCE).unwrap()),
        )
        .unwrap();
        for (position, score) in positions.iter().take(2).zip(3..=4) {
            let amount = subsidy_atoms_for_score(score, &CADENCE).unwrap()
                + u64::from(&position.block_hash == first);
            insert_coin(
                &mut projected,
                reward(&corpus[&position.block_hash], amount),
            )
            .unwrap();
        }
        assert_eq!(fees.hypothetical_newly_matured_rewards, 3);
        assert_eq!(
            fees.hypothetical_post_maturity_state_root,
            projected.compute_state_root_v3().unwrap()
        );
        // A PoW-valid merge with an arbitrary root must not pass the strict
        // trial. Re-mine the candidate with the independently derived root.
        assert!(verify_dormant_native_sibling_merge_root(
            CHAIN, NS, &g, &join.hash, &corpus, &CADENCE, 0,
        )
        .is_err());
        let bound_join = mine_with_parents(
            vec![a.hash.clone(), b.hash.clone()],
            4,
            &owner,
            projected.compute_state_root_v3().unwrap(),
            vec![],
        );
        let mut bound_corpus = corpus.clone();
        bound_corpus.remove(&join.hash);
        bound_corpus.insert(bound_join.hash.clone(), bound_join.clone());
        let bound = verify_dormant_native_sibling_merge_root(
            CHAIN,
            NS,
            &g,
            &bound_join.hash,
            &bound_corpus,
            &CADENCE,
            0,
        )
        .unwrap();
        assert_eq!(
            bound.hypothetical_post_maturity_state_root,
            bound_join.header.state_root
        );
        let blue_policy = DormantNativeEconomicSchedulePolicyV3 {
            trial_k: 0,
            ordinal_policy: DormantNativeEconomicOrdinalPolicyV3::SelectedAndBlueOnly,
        };
        assert_ne!(
            bound.hypothetical_post_maturity_state_root,
            blue_expected.compute_state_root_v3().unwrap()
        );
        assert!(verify_dormant_native_sibling_merge_root_with_policy(
            CHAIN,
            NS,
            &g,
            &bound_join.hash,
            &bound_corpus,
            &CADENCE,
            blue_policy,
        )
        .is_err());
        let blue_join = mine_with_parents(
            vec![a.hash.clone(), b.hash.clone()],
            4,
            &owner,
            blue_expected.compute_state_root_v3().unwrap(),
            vec![],
        );
        let mut blue_corpus = corpus.clone();
        blue_corpus.remove(&join.hash);
        blue_corpus.insert(blue_join.hash.clone(), blue_join.clone());
        let blue_bound = verify_dormant_native_sibling_merge_root_with_policy(
            CHAIN,
            NS,
            &g,
            &blue_join.hash,
            &blue_corpus,
            &CADENCE,
            blue_policy,
        )
        .unwrap();
        let pinned = inspect_dormant_native_sibling_sequence_monetary_commitment(
            CHAIN,
            NS,
            &g,
            &blue_join.hash,
            &blue_corpus,
            &CADENCE,
            blue_policy,
            1,
        )
        .unwrap();
        assert_eq!(
            verify_dormant_native_retarget_monetary_commitment(
                CHAIN,
                NS,
                &g,
                &blue_join.hash,
                &blue_corpus,
                &CADENCE,
                blue_policy,
                1,
            )
            .unwrap(),
            pinned
        );
        // Re-mine the final merge at a genuinely valid but incorrect target.
        // Its committed UTXO root and signed history remain valid; its own
        // new reward remains pending. Monetary-only verification is not
        // sufficient to establish target correctness.
        let mut wrong_header = blue_join.header.clone();
        wrong_header.difficulty = 0x203f_ffff;
        wrong_header.nonce = (0..4096)
            .find(|nonce| {
                wrong_header.nonce = *nonce;
                evaluate_v3_header_pow(&wrong_header, CHAIN)
                    .unwrap()
                    .pow
                    .accepted
            })
            .unwrap();
        let wrong =
            build_block_envelope_v3(CHAIN, wrong_header, blue_join.transactions.clone()).unwrap();
        let mut wrong_corpus = blue_corpus.clone();
        wrong_corpus.remove(&blue_join.hash);
        wrong_corpus.insert(wrong.hash.clone(), wrong.clone());
        assert!(inspect_dormant_native_sibling_sequence_monetary_commitment(
            CHAIN,
            NS,
            &g,
            &wrong.hash,
            &wrong_corpus,
            &CADENCE,
            blue_policy,
            1,
        )
        .is_ok());
        let error = verify_dormant_native_retarget_monetary_commitment(
            CHAIN,
            NS,
            &g,
            &wrong.hash,
            &wrong_corpus,
            &CADENCE,
            blue_policy,
            1,
        )
        .unwrap_err();
        assert!(error.to_string().contains("unexpected difficulty"));
        let admission = inspect_dormant_native_candidate_admission_report(
            CHAIN,
            NS,
            &g,
            &blue_join.hash,
            &blue_corpus,
            &CADENCE,
            blue_policy,
        )
        .unwrap();
        assert_eq!(admission.merge_stages, 1);
        assert_eq!(admission.monetary_commitment, pinned);
        assert_eq!(admission.monetary.state_root, blue_join.header.state_root);
        assert_eq!(
            admission.monetary.total_subsidy_atoms,
            blue_bound.hypothetical_total_issued_atoms
        );
        assert_eq!(blue_bound.policy, blue_policy.ordinal_policy);
        assert_eq!(
            blue_bound.hypothetical_post_maturity_state_root,
            blue_join.header.state_root
        );
        assert_eq!(blue_bound.accepted, blue_fees.accepted);
        assert_eq!(blue_bound.excluded_by_policy, blue_fees.excluded_by_policy);
        assert_eq!(blue_bound.total_fees, blue_fees.total_fees);
        assert_eq!(
            blue_bound.hypothetical_total_issued_atoms,
            blue_fees.hypothetical_total_issued_atoms
        );
        assert!(verify_dormant_native_sibling_merge_root(
            CHAIN,
            NS,
            &g,
            &blue_join.hash,
            &blue_corpus,
            &CADENCE,
            0,
        )
        .is_err());
        assert!(verify_dormant_native_sibling_merge_root_with_policy(
            CHAIN,
            NS,
            &g,
            &join.hash,
            &corpus,
            &CADENCE,
            blue_policy,
        )
        .is_err());
        // Continue the selected/blue-only history through another genuine
        // diamond. Both branches spend the same previously matured reward.
        // Build every expected state independently of the replay helpers.
        let common_reward = reward(&b2, subsidy_atoms_for_score(2, &CADENCE).unwrap());
        let make_spend = |nonce| {
            let mut tx = signed_spend(&key, &common_reward.outpoint, common_reward.amount);
            tx.nonce = nonce;
            tx.inputs[0].signature = hex::encode(
                key.sign(&signing_message_v2(&tx, CHAIN).unwrap())
                    .to_bytes(),
            );
            tx.txid = compute_txid_v2(&tx, CHAIN).unwrap();
            tx
        };
        let mut mature_opening = UtxoState::default();
        for coin in blue_expected.utxos.values() {
            if coin.outpoint != common_reward.outpoint {
                insert_coin(&mut mature_opening, coin.clone()).unwrap();
            }
        }
        insert_coin(
            &mut mature_opening,
            reward(&blue_join, subsidy_atoms_for_score(4, &CADENCE).unwrap()),
        )
        .unwrap();
        let next_output = |tx: &Transaction| Utxo {
            outpoint: OutPoint {
                txid: tx.txid.clone(),
                index: 0,
            },
            address: tx.outputs[0].address.clone(),
            amount: tx.outputs[0].amount,
            coinbase: false,
            height: 5,
        };
        let next_branch = |nonce| {
            let tx = make_spend(nonce);
            let mut state = mature_opening.clone();
            insert_coin(&mut state, next_output(&tx)).unwrap();
            mine(
                &blue_join.hash,
                5,
                &owner,
                state.compute_state_root_v3().unwrap(),
                vec![tx],
            )
        };
        let c = next_branch(1001);
        let d = next_branch(1002);
        let provisional = mine_with_parents(
            vec![c.hash.clone(), d.hash.clone()],
            6,
            &owner,
            "ed".repeat(32),
            vec![],
        );
        let mut second_corpus = blue_corpus.clone();
        for block in [&c, &d, &provisional] {
            second_corpus.insert(block.hash.clone(), block.clone());
        }
        let headers = second_corpus
            .iter()
            .map(|(hash, body)| (hash.clone(), body.header.clone()))
            .collect();
        let second_schedule = inspect_dormant_native_economic_schedule(
            CHAIN,
            NS,
            &g,
            &provisional.hash,
            &headers,
            &CADENCE,
            blue_policy,
        )
        .unwrap();
        let selected = second_schedule
            .positions
            .iter()
            .find(|p| p.economic_score == Some(5))
            .unwrap();
        assert!(selected.block_hash == c.hash || selected.block_hash == d.hash);
        let (eligible, excluded) = if selected.block_hash == c.hash {
            (&c, &d)
        } else {
            (&d, &c)
        };
        let mut next_expected = mature_opening;
        insert_coin(&mut next_expected, next_output(&eligible.transactions[1])).unwrap();
        insert_coin(
            &mut next_expected,
            reward(eligible, subsidy_atoms_for_score(5, &CADENCE).unwrap() + 1),
        )
        .unwrap();
        let next_join = mine_with_parents(
            vec![c.hash.clone(), d.hash.clone()],
            6,
            &owner,
            next_expected.compute_state_root_v3().unwrap(),
            vec![],
        );
        second_corpus.remove(&provisional.hash);
        second_corpus.insert(next_join.hash.clone(), next_join.clone());
        let reports = verify_dormant_native_sibling_merge_sequence_with_policy(
            CHAIN,
            NS,
            &g,
            &next_join.hash,
            &second_corpus,
            &CADENCE,
            blue_policy,
            2,
        )
        .unwrap();
        assert_eq!(reports[0], blue_bound);
        assert_eq!(reports[1].total_fees, 1);
        assert_eq!(
            reports[1].accepted,
            vec![(eligible.hash.clone(), eligible.transactions[1].txid.clone())]
        );
        assert_eq!(
            reports[1].excluded_by_policy,
            vec![(excluded.hash.clone(), excluded.transactions[1].txid.clone())]
        );
        assert!(reports[1].skipped.is_empty());
        assert_eq!(reports[1].fees_by_block[&excluded.hash], 0);
        assert_eq!(reports[1].hypothetical_reward_positions.len(), 2);
        assert_eq!(
            reports[1].hypothetical_post_maturity_state_root,
            next_expected.compute_state_root_v3().unwrap()
        );
        assert_eq!(
            reports[1].hypothetical_total_issued_atoms,
            total_supply_atoms_for_score(6, &CADENCE).unwrap()
        );
        assert_eq!(
            reports[1].hypothetical_post_maturity_pending_atoms,
            subsidy_atoms_for_score(6, &CADENCE).unwrap()
        );
        assert_eq!(
            reports[1].hypothetical_post_maturity_spendable_atoms
                + reports[1].hypothetical_post_maturity_pending_atoms,
            reports[1].hypothetical_total_issued_atoms
        );
        assert!(verify_dormant_native_sibling_merge_sequence(
            CHAIN,
            NS,
            &g,
            &next_join.hash,
            &second_corpus,
            &CADENCE,
            0,
            2,
        )
        .is_err());

        assert_eq!(bound.accepted, fees.accepted);
        assert_eq!(bound.skipped, fees.skipped);
        assert_eq!(bound.total_fees, fees.total_fees);
        assert_eq!(
            bound.hypothetical_total_issued_atoms,
            fees.hypothetical_total_issued_atoms
        );
        assert_eq!(
            fees.hypothetical_post_maturity_pending_atoms,
            subsidy_atoms_for_score(5, &CADENCE).unwrap()
        );
        assert_eq!(
            fees.hypothetical_post_maturity_spendable_atoms,
            total_supply_atoms_for_score(4, &CADENCE).unwrap()
        );
        assert_ne!(
            report.parent_reports[&a.hash].state_root,
            report.parent_reports[&b.hash].state_root
        );
        // The same signed transaction included in two sibling blocks is a
        // duplicate inclusion, not two distinct competing spends.
        let duplicate = mine(
            &b2.hash,
            3,
            "pulse1otherminer",
            branch_root(&spend_a),
            vec![spend_a],
        );
        let duplicate_join = mine_with_parents(
            vec![a.hash.clone(), duplicate.hash.clone()],
            4,
            &owner,
            "ab".repeat(32),
            vec![],
        );
        let mut repeated = corpus.clone();
        repeated.remove(&b.hash);
        repeated.remove(&join.hash);
        repeated.insert(duplicate.hash.clone(), duplicate);
        repeated.insert(duplicate_join.hash.clone(), duplicate_join.clone());
        let repeated_report = inspect_dormant_native_merge_parent_linear_trials(
            CHAIN,
            NS,
            &g,
            &duplicate_join.hash,
            &repeated,
            &CADENCE,
            0,
        )
        .unwrap();
        assert!(repeated_report.competing_spends.is_empty());
        let duplicate_fees = inspect_dormant_native_sibling_fee_trial(
            CHAIN,
            NS,
            &g,
            &duplicate_join.hash,
            &repeated,
            &CADENCE,
            0,
        )
        .unwrap();
        assert_eq!(duplicate_fees.accepted.len(), 1);
        assert_eq!(duplicate_fees.skipped.len(), 1);
        assert_eq!(duplicate_fees.accepted[0].1, duplicate_fees.skipped[0].1);
        assert_eq!(duplicate_fees.total_fees, 1);
        assert_eq!(
            duplicate_fees
                .hypothetical_reward_positions
                .iter()
                .map(|position| position.accepted_fees_atoms)
                .sum::<u64>(),
            1
        );
        let forged = mine(&b2.hash, 3, &owner, "ff".repeat(32), vec![spend_b]);
        let bad_join = mine_with_parents(
            vec![a.hash.clone(), forged.hash.clone()],
            4,
            &owner,
            "ab".repeat(32),
            vec![],
        );
        let mut bad = corpus;
        bad.remove(&b.hash);
        bad.remove(&join.hash);
        bad.insert(forged.hash.clone(), forged);
        bad.insert(bad_join.hash.clone(), bad_join.clone());
        assert!(inspect_dormant_native_merge_parent_linear_trials(
            CHAIN,
            NS,
            &g,
            &bad_join.hash,
            &bad,
            &CADENCE,
            0,
        )
        .is_err());
    }
}

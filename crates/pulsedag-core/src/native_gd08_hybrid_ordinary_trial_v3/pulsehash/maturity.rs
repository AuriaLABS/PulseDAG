//! Offline, forward-only D=8 replay through the first two maturities.
//! The caller fixes the authenticated fork and one explicit hypothesis.
//! Only verified pairs above a shared 7,200 tip can be compared here.

use std::collections::BTreeSet;

use super::*;
use crate::block_envelope_v3::inspect_dormant_native_hybrid_witness_root_v3;
use crate::header_v3::compute_block_hash_v3;
use crate::pow_v3::pulsehash_cpu_study::CpuJob;
use crate::protocol::BLOCK_HEADER_VERSION_V3;
use crate::retarget_v3::{
    expected_difficulty_for_pulsehash_d8_window_ns, V3RetargetSample, PRODUCTION_V3_RETARGET_WINDOW,
};
use std::{collections::VecDeque, sync::Arc};

const LAST_SCORE: u64 = 7_202;

struct StagedCoins {
    live: BTreeMap<OutPoint, Utxo>,
    released: usize,
    released_atoms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(test, derive(serde::Serialize))]
pub struct Boundary {
    pub score: u64,
    pub height: u64,
    pub tip: BlockId,
    pub root: String,
    pub issued: u64,
    pub reserved: u64,
    pub balance: u64,
    pub fees: u64,
}

/// Commitments to a verified view. These are outputs of replay, never inputs
/// to the evaluator. Both digests cover red blocks as well as paid positions.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ReplayCommitments {
    pub chain: String,
    pub genesis: String,
    pub eligible_only: bool,
    pub generation: u64,
    pub history: String,
    pub order: String,
}

/// Fork a verified parent without accepting caller-supplied coins or history.
/// Only the immutable chain profile is shared between the two views.
#[derive(Clone)]
pub struct FirstMaturity<'a> {
    binding: &'a ChainBindingV3,
    profile: Arc<CpuProfile>,
    samples: Vec<V3RetargetSample>,
    blue_score: u64,
    seen: BTreeSet<String>,
    pending: VecDeque<(u64, Utxo)>,
    live: BTreeMap<OutPoint, Utxo>,
    current: Boundary,
    pair_base: Option<BlockId>,
    eligible_only: bool,
    ordered: Vec<(BlockId, DormantGd08AnchorSlot)>,
    spine_len: usize,
}

fn sample(header: &BlockHeaderV3) -> V3RetargetSample {
    V3RetargetSample {
        timestamp_ns: header.timestamp_ns,
        bits: header.difficulty,
    }
}

impl<'a> FirstMaturity<'a> {
    pub(super) fn from_prefix(
        binding: &'a ChainBindingV3,
        blocks: &BTreeMap<BlockId, BlockEnvelopeV3>,
        tip: &BlockId,
        prefix: Projection,
        order: DormantGd08OrderPreview,
    ) -> Result<Self, PulseError> {
        let Projection { ordinary, rewards } = prefix;
        if rewards.economic_score < 2 || !ordinary.final_rows.is_empty() {
            return Err(reject("expected two pending rewards and no opening coins"));
        }
        let genesis = hex::encode(binding.genesis_hash());
        let samples = ordinary
            .ordered
            .iter()
            .rev()
            .filter(|entry| entry.role == DormantGd08Role::Selected)
            .map(|entry| sample(&blocks[&entry.block_hash].header))
            .chain(std::iter::once(sample(&blocks[&genesis].header)))
            .take(PRODUCTION_V3_RETARGET_WINDOW)
            .collect();
        let mut pending = VecDeque::new();
        let mut seen = BTreeSet::new();
        for position in rewards.positions {
            let Some(score) = position.score else {
                continue;
            };
            let outpoint =
                settlement_outpoint_v3(binding.chain_id(), &position.block, &position.claim);
            if !seen.insert(outpoint.txid.clone()) {
                return Err(reject("duplicate settlement identity"));
            }
            // Later rewards stay in the aggregate reserve for this entire study.
            if score <= 2 {
                let coin = Utxo {
                    outpoint,
                    address: position.beneficiary,
                    amount: position.reserve,
                    coinbase: true,
                    height: blocks[&position.block].header.height,
                };
                pending.push_back((score, coin));
            }
        }
        let header = &blocks[tip].header;
        let ordered = order
            .ordered
            .into_iter()
            .map(|id| {
                let slot = order.slots[&id];
                (id, slot)
            })
            .collect();
        Ok(Self {
            binding,
            profile: Arc::new(CpuProfile::new(binding.chain_id())?),
            samples,
            blue_score: header.blue_score,
            seen,
            pending,
            live: BTreeMap::new(),
            pair_base: None,
            eligible_only: ordinary.hypothesis == DormantGd08OrdinaryHypothesisV3::EligibleOnly,
            ordered,
            spine_len: order.selected_spine.len(),
            current: Boundary {
                score: rewards.economic_score,
                height: header.height,
                tip: tip.clone(),
                root: ordinary.state_root,
                issued: rewards.issued_atoms,
                reserved: rewards.reserved_atoms,
                balance: 0,
                fees: 0,
            },
        })
    }

    pub fn boundary(&self) -> &Boundary {
        &self.current
    }

    pub fn coins(&self) -> &BTreeMap<OutPoint, Utxo> {
        &self.live
    }

    /// Hash the exact fork and suffix only at a journal or work boundary.
    pub fn commitments(&self, generation: u64) -> ReplayCommitments {
        let genesis = hex::encode(self.binding.genesis_hash());
        let chain = self.binding.chain_id();
        let history = self.profile.history_commitment(
            &genesis,
            generation,
            &self.current.tip,
            self.ordered
                .iter()
                .skip(1)
                .map(|(id, _)| id.as_str())
                .collect(),
        );
        let order = authenticated_order_digest(
            chain,
            self.spine_len,
            self.ordered.iter().map(|(id, slot)| (id.as_str(), *slot)),
        );
        ReplayCommitments {
            chain: chain.to_owned(),
            genesis,
            eligible_only: self.eligible_only,
            generation,
            history: hex::encode(history),
            order,
        }
    }

    /// Derive the selected child from the verified view and local body.
    /// Neither a parent nor a target, score or root comes from a worker.
    pub fn build_draft(
        &self,
        timestamp_ns: u64,
        transactions: Vec<Transaction>,
    ) -> Result<BlockEnvelopeV3, PulseError> {
        if !self.eligible_only || !(1..=2).contains(&transactions.len()) {
            return Err(reject("expected eligible claim and optional spend"));
        }
        let merkle_root = inspect_dormant_native_hybrid_witness_root_v3(
            &transactions,
            self.binding,
            DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS,
        )?;
        let header = BlockHeaderV3 {
            version: BLOCK_HEADER_VERSION_V3,
            parents: vec![self.current.tip.clone()],
            timestamp_ns,
            difficulty: self.next_bits()?,
            nonce: 0,
            merkle_root,
            // Validate the envelope on a disposable header before deriving
            // the closing root. No provisional hash is retained or published.
            state_root: self.current.root.clone(),
            blue_score: add(self.blue_score, 1)?,
            height: add(self.current.height, 1)?,
        };
        let score = self.next_score(&header)?;
        let mut block = BlockEnvelopeV3 {
            chain_id: self.binding.chain_id().to_owned(),
            hash: compute_block_hash_v3(&header, self.binding.chain_id())?,
            header,
            transactions,
        };
        reward_claim(&block, self.binding)?;
        let staged = self.stage_coins(&block, score)?;
        block.header.state_root = live_root(&staged.live)?;
        block.hash.clear();
        Ok(block)
    }

    /// Preflight an unsolved draft against a disposable copy. No unmined
    /// view escapes this method. A solved block must still go through append.
    pub fn prepare_job_id(
        &self,
        generation: u64,
        draft: &BlockEnvelopeV3,
    ) -> Result<String, PulseError> {
        use sha3::{Digest, Sha3_256};
        if !self.eligible_only
            || generation == 0
            || !draft.hash.is_empty()
            || draft.header.nonce != 0
        {
            return Err(reject("expected eligible-only nonce-zero draft"));
        }
        let (score, bits) = self.next_header(&draft.header)?;
        self.profile.prepare(&draft.header, bits)?;
        let mut block = draft.clone();
        block.hash = compute_block_hash_v3(&block.header, self.binding.chain_id())?;
        self.clone().apply_child(&block, score)?;

        let pin = self.commitments(generation);
        let edge = &self.current;
        let mut digest = Sha3_256::new();
        digest.update(b"PulseDAG/PulseHash-D8/maturity-job/v2\0");
        digest.update(generation.to_le_bytes());
        for field in [&pin.history, &pin.order, &edge.root, &block.hash] {
            digest.update(field.as_bytes());
        }
        for value in [
            edge.score,
            edge.balance,
            edge.reserved,
            edge.issued,
            edge.fees,
        ] {
            digest.update(value.to_le_bytes());
        }
        Ok(hex::encode(digest.finalize()))
    }

    /// Only start a worker lane for the independently replayed proposal.
    /// The caller supplies its local publication generation and nonce-zero
    /// draft. None of the three fields received over RPC selects the matrix,
    /// target or body. Borrowing the view keeps it fixed during the search.
    pub fn checked_worker_job(
        &self,
        generation: u64,
        local: &BlockEnvelopeV3,
        chain: &str,
        header: &BlockHeaderV3,
        id: &str,
    ) -> Result<CpuJob<'_>, PulseError> {
        if chain != self.binding.chain_id() || local.chain_id != chain || header != &local.header {
            return Err(reject("work differs from locally derived chain or header"));
        }
        if self.prepare_job_id(generation, local)? != id {
            return Err(reject(
                "work differs from locally replayed generation or history",
            ));
        }
        self.profile.prepare(&local.header, self.next_bits()?)
    }

    /// Compare two completed, equally long selected branches of this study.
    /// Both views must have independently verified the same opening tip.
    pub fn wins_maturity_pair(&self, incumbent: &Self) -> Result<bool, PulseError> {
        if self.current.score != LAST_SCORE
            || incumbent.current.score != LAST_SCORE
            || self.pair_base.is_none()
            || self.pair_base != incumbent.pair_base
            || self.binding != incumbent.binding
            || self.blue_score != incumbent.blue_score
            || self.current.height != incumbent.current.height
        {
            return Err(reject("expected complete pairs from one opening"));
        }
        let targets = |v: &Self| [v.samples[1].bits, v.samples[0].bits];
        let work = compare_d8_pair_work(targets(self), targets(incumbent))?;
        Ok(work
            .then_with(|| incumbent.current.tip.cmp(&self.current.tip))
            .is_gt())
    }

    /// One selected child only. Check every proof, spend and state commitment
    /// before advancing the window or consuming a pending reward.
    pub fn append(&mut self, block: &BlockEnvelopeV3) -> Result<(), PulseError> {
        let (score, bits) = self.next_header(&block.header)?;
        if self.profile.verify_header(&block.header, bits)?.block_hash != block.hash {
            return Err(reject("incorrect D=8 identity"));
        }
        self.apply_child(block, score)
    }

    fn next_header(&self, header: &BlockHeaderV3) -> Result<(u64, u32), PulseError> {
        Ok((self.next_score(header)?, self.next_bits()?))
    }

    fn next_score(&self, header: &BlockHeaderV3) -> Result<u64, PulseError> {
        let prior = &self.current;
        let score = add(prior.score, 1)?;
        let cadence = &PRODUCTION_CADENCE_V3;
        if score > LAST_SCORE
            || economic_maturity_reached(3, score, cadence).map_err(|e| reject(e.to_string()))?
        {
            return Err(reject("outside first two maturities"));
        }
        if header.parents.as_slice() != std::slice::from_ref(&prior.tip)
            || header.height != add(prior.height, 1)?
            || header.blue_score != add(self.blue_score, 1)?
            || header.timestamp_ns <= self.samples[0].timestamp_ns
        {
            return Err(reject("expected a direct selected child"));
        }
        Ok(score)
    }

    fn next_bits(&self) -> Result<u32, PulseError> {
        Ok(
            expected_difficulty_for_pulsehash_d8_window_ns(&self.samples)
                .map_err(|e| reject(format!("{e:?}")))?
                .expected_bits,
        )
    }

    fn stage_coins(&self, block: &BlockEnvelopeV3, score: u64) -> Result<StagedCoins, PulseError> {
        let cadence = &PRODUCTION_CADENCE_V3;
        let mut live = self.live.clone();
        stage_linear_spends(block, self.binding, &mut live)?;
        let mut released_atoms = 0;
        let mut released = 0;
        for (origin, coin) in &self.pending {
            if !economic_maturity_reached(*origin, score, cadence)
                .map_err(|e| reject(e.to_string()))?
            {
                break;
            }
            if live.insert(coin.outpoint.clone(), coin.clone()).is_some() {
                return Err(reject("duplicate mature outpoint"));
            }
            released_atoms = add(released_atoms, coin.amount)?;
            released += 1;
        }
        Ok(StagedCoins {
            live,
            released,
            released_atoms,
        })
    }

    fn apply_child(&mut self, block: &BlockEnvelopeV3, score: u64) -> Result<(), PulseError> {
        let prior = &self.current;
        let header = &block.header;
        let cadence = &PRODUCTION_CADENCE_V3;
        let StagedCoins {
            live,
            released,
            released_atoms,
        } = self.stage_coins(block, score)?;
        let claim = reward_claim(block, self.binding)?;
        let settlement = settlement_outpoint_v3(self.binding.chain_id(), &block.hash, &claim.txid);
        let spend = ordinary(block)?.first();
        if self.seen.contains(&settlement.txid)
            || spend.is_some_and(|tx| tx.txid == settlement.txid || self.seen.contains(&tx.txid))
        {
            return Err(reject("reused output identity"));
        }
        let fee = spend.map_or(0, |tx| tx.fee);
        let subsidy = subsidy_atoms_for_score(score, cadence).map_err(|e| reject(e.to_string()))?;
        let issued = add(prior.issued, subsidy)?;
        let reserved = add(prior.reserved, add(subsidy, fee)?)?
            .checked_sub(released_atoms)
            .ok_or_else(|| reject("reserve underflow"))?;
        let balance = live
            .values()
            .try_fold(0, |sum, coin| add(sum, coin.amount))?;
        let supply =
            total_supply_atoms_for_score(score, cadence).map_err(|e| reject(e.to_string()))?;
        if issued != supply || add(reserved, balance)? != issued {
            return Err(reject("first maturity conservation failure"));
        }
        let root = live_root(&live)?;
        if header.state_root != root {
            return Err(reject("first maturity root mismatch"));
        }
        let next = Boundary {
            score,
            height: header.height,
            tip: block.hash.clone(),
            root,
            issued,
            reserved,
            balance,
            fees: add(prior.fees, fee)?,
        };
        if score == LAST_SCORE - 1 {
            self.pair_base = Some(prior.tip.clone());
        }
        self.pending.drain(..released);
        self.seen.insert(settlement.txid);
        if let Some(tx) = spend {
            self.seen.insert(tx.txid.clone());
        }
        self.samples.insert(0, sample(header));
        self.samples.truncate(PRODUCTION_V3_RETARGET_WINDOW);
        self.ordered.push((
            block.hash.clone(),
            DormantGd08AnchorSlot {
                anchor: self.spine_len,
                role: DormantGd08Role::Selected,
            },
        ));
        self.spine_len += 1;
        self.blue_score = header.blue_score;
        self.live = live;
        self.current = next;
        Ok(())
    }
}

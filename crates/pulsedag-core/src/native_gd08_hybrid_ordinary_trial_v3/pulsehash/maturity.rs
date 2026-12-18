//! Offline, forward-only D=8 replay through the first two maturities.
//! The caller fixes the authenticated fork and one explicit hypothesis.
//! Only verified pairs above a shared 7,200 tip can be compared here.

use super::*;
use crate::retarget_v3::{
    expected_difficulty_for_pulsehash_d8_window_ns, V3RetargetSample, PRODUCTION_V3_RETARGET_WINDOW,
};
use std::{collections::VecDeque, sync::Arc};

const LAST_SCORE: u64 = 7_202;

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
        Ok(Self {
            binding,
            profile: Arc::new(CpuProfile::new(binding.chain_id())?),
            samples,
            blue_score: header.blue_score,
            seen,
            pending,
            live: BTreeMap::new(),
            pair_base: None,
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
        let prior = &self.current;
        let header = &block.header;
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
        let bits = expected_difficulty_for_pulsehash_d8_window_ns(&self.samples)
            .map_err(|e| reject(format!("{e:?}")))?
            .expected_bits;
        if self.profile.verify_header(header, bits)?.block_hash != block.hash {
            return Err(reject("incorrect D=8 identity"));
        }
        let mut live = self.live.clone();
        stage_linear_spends(block, self.binding, &mut live)?;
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
        let mut reserved = add(prior.reserved, add(subsidy, fee)?)?;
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
            reserved = reserved
                .checked_sub(coin.amount)
                .ok_or_else(|| reject("reserve underflow"))?;
            released += 1;
        }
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
        self.blue_score = header.blue_score;
        self.live = live;
        self.current = next;
        Ok(())
    }
}

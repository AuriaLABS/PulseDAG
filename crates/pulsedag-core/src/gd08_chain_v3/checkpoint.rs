//! Continue an accepted history from its finality point instead of genesis.
//!
//! A checkpoint holds the monetary state at the finality point and the few blocks that
//! later ones can still refer to but that can no longer be accepted again. The blocks
//! above the point are not part of it: whoever resumes accepts them again with every
//! check, and each of them commits to the state it was built on.
//!
//! The point's own state root covers the spendable outputs only. Pending rewards, the
//! provenance of spent outputs and the derived values of old blocks are covered by
//! nothing in the chain, so a checkpoint is only as good as its origin. The caller must
//! authenticate [`Gd08CheckpointV3::digest`] before it resumes.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{reject, Gd08ChainV3, Gd08LedgerV3, GhostdagIndexV3, RETAINED_CHANGES};
use crate::{
    block_envelope_v3::{
        validate_dormant_native_hybrid_witness_envelope_v3, BlockEnvelopeV3,
        DormantNativeHybridBodyBudgetV3,
    },
    errors::PulseError,
    gd08_ledger_v3::Gd08LedgerRowsV3,
    ghostdag_index_v3::{CutBlockV3, FINALITY_DEPTH_V3, GHOSTDAG_K_V3, MERGE_DEPTH_V3},
    monetary_v3::{MonetaryCadenceSegment, PRODUCTION_CADENCE_V3},
    pow_v3::pulsehash_cpu_study::CpuProfile,
    spend_authorization_v3::StoredRowsV3,
    tx_v3::ChainBindingV3,
    types::BlockId,
};

pub use crate::spend_authorization_v3::ProvenanceStoreV3;

const DOMAIN: &[u8] = b"PulseDAG:gd08-checkpoint:v2";

const MANIFEST_DOMAIN: &[u8] = b"PulseDAG:gd08-checkpoint-manifest:v1";

/// Digest of the record under which a writer stores a checkpoint.
pub fn gd08_manifest_digest_v3(record: &[u8]) -> [u8; 32] {
    Sha256::new_with_prefix(MANIFEST_DOMAIN)
        .chain_update(record)
        .finalize()
        .into()
}

/// Whether a stored body belongs to its ID. For blocks that are not accepted again.
pub fn check_stored_body_v3(
    block: &BlockEnvelopeV3,
    binding: &ChainBindingV3,
) -> Result<(), PulseError> {
    validate_dormant_native_hybrid_witness_envelope_v3(
        block,
        binding,
        DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS,
    )
}

/// Plain data. Every list has one canonical order.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gd08CheckpointV3 {
    chain_id: String,
    genesis_hash: String,
    k: usize,
    point: BlockId,
    blocks: Vec<CutBlockV3>,
    ledger: Gd08LedgerRowsV3,
}

/// A checkpoint and what the writer has to store with it.
#[derive(Debug, Clone)]
pub struct Gd08CutV3 {
    pub checkpoint: Gd08CheckpointV3,
    /// New provenance rows. Added to those of earlier checkpoints they are complete, and
    /// the checkpoint commits to how they came about.
    pub rows: StoredRowsV3,
    /// The accepted blocks whose bodies [`Gd08ChainV3::resume`] needs.
    pub kept: BTreeSet<BlockId>,
}

impl Gd08CheckpointV3 {
    /// The finality point that this state belongs to.
    pub fn point(&self) -> &str {
        &self.point
    }

    pub fn blocks(&self) -> &[CutBlockV3] {
        &self.blocks
    }

    /// Commits to every field, and through one of them to the provenance.
    pub fn digest(&self) -> Result<[u8; 32], PulseError> {
        struct Sink(Sha256);
        impl std::io::Write for Sink {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.update(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut sink = Sink(Sha256::new_with_prefix(DOMAIN));
        serde_json::to_writer(&mut sink, self).map_err(|error| reject(error.to_string()))?;
        Ok(sink.0.finalize().into())
    }
}

impl<'a> Gd08ChainV3<'a> {
    /// The state at the finality point, or `None` while that is still where this history
    /// starts. The ledger goes there and stays, so that [`Self::forget_below_finality`] never
    /// replays older blocks with rows that belong to later ones.
    pub fn checkpoint(&mut self) -> Result<Option<Gd08CutV3>, PulseError> {
        let point = self.index.finality_point().to_owned();
        if point == self.base.0 {
            return Ok(None);
        }
        self.move_to(&point)?;
        let index = self.index.cut();
        let checkpoint = Gd08CheckpointV3 {
            chain_id: self.binding.chain_id().to_owned(),
            genesis_hash: hex::encode(self.binding.genesis_hash()),
            k: index.k(),
            blocks: index.cut_blocks(),
            ledger: self.ledger.rows(|id| index.contains(id)),
            point,
        };
        let cut = Gd08CutV3 {
            checkpoint,
            rows: self.ledger.provenance_rows(),
            kept: self
                .bodies
                .keys()
                .filter(|id| index.keeps_body(id))
                .cloned()
                .collect(),
        };
        Ok(Some(cut))
    }

    /// Drop everything that no later block can need. The history then starts at the
    /// finality point and keeps the bodies of the blocks that do not lie below it.
    /// Only directly after [`Self::checkpoint`], once `store` has its rows. A store that is
    /// ahead of the ledger would show it transactions before their block.
    pub fn forget_below_finality(
        &mut self,
        store: Arc<dyn ProvenanceStoreV3>,
    ) -> Result<(), PulseError> {
        let point = self.index.finality_point().to_owned();
        if point == self.base.0 {
            return Ok(());
        }
        if self.at != point {
            return Err(reject(
                "nothing may be forgotten without a stored checkpoint",
            ));
        }
        let index = self.index.cut();
        let rows = self.ledger.rows(|id| index.contains(id));
        let header = index
            .header(&point)
            .ok_or_else(|| reject("missing finality point"))?;
        let ledger = Gd08LedgerV3::from_rows(
            self.binding,
            self.base.1.cadence(),
            rows,
            header,
            store.clone(),
        )?;
        self.ledger.store_provenance(store)?;
        // The ledger in use keeps rows that the retained changes still name.
        self.base = (point, ledger);
        self.bodies.retain(|id, _| index.keeps_body(id));
        self.index = index;
        let tip = self.tip.clone();
        self.move_to(&tip)?;
        let index = &self.index;
        self.changes.retain(|id, _| index.keeps_body(id));
        self.retained.retain(|id| index.keeps_body(id));
        Ok(())
    }

    /// Continue from an authenticated checkpoint. `later` are the accepted blocks that
    /// do not lie below its point, in the order of acceptance, each parent first. `store`
    /// has the provenance rows of this checkpoint and all before it.
    pub fn resume(
        binding: &'a ChainBindingV3,
        profile: &'a CpuProfile,
        checkpoint: Gd08CheckpointV3,
        store: Arc<dyn ProvenanceStoreV3>,
        later: impl IntoIterator<Item = BlockEnvelopeV3>,
    ) -> Result<Self, PulseError> {
        let depths = (MERGE_DEPTH_V3, FINALITY_DEPTH_V3);
        Self::resume_with_depths(binding, profile, checkpoint, store, later, depths)
    }

    /// See [`Self::new_with_depths`].
    #[doc(hidden)]
    pub fn resume_with_depths(
        binding: &'a ChainBindingV3,
        profile: &'a CpuProfile,
        checkpoint: Gd08CheckpointV3,
        store: Arc<dyn ProvenanceStoreV3>,
        later: impl IntoIterator<Item = BlockEnvelopeV3>,
        depths: (u64, u64),
    ) -> Result<Self, PulseError> {
        let rules = (GHOSTDAG_K_V3, &PRODUCTION_CADENCE_V3[..]);
        Self::resume_with(binding, profile, checkpoint, store, later, rules, depths)
    }

    pub(super) fn resume_with(
        binding: &'a ChainBindingV3,
        profile: &'a CpuProfile,
        checkpoint: Gd08CheckpointV3,
        store: Arc<dyn ProvenanceStoreV3>,
        later: impl IntoIterator<Item = BlockEnvelopeV3>,
        (k, cadence): (usize, &'a [MonetaryCadenceSegment]),
        depths: (u64, u64),
    ) -> Result<Self, PulseError> {
        if checkpoint.chain_id != binding.chain_id()
            || checkpoint.genesis_hash != hex::encode(binding.genesis_hash())
            || profile.chain_id() != binding.chain_id()
            || checkpoint.k != k
        {
            return Err(reject("checkpoint belongs to another chain"));
        }
        let point = checkpoint.point;
        let mut index = GhostdagIndexV3::resume(binding.chain_id(), k, &checkpoint.blocks, &point)?;
        index.set_depth(depths.0, depths.1);
        let header = index
            .header(&point)
            .ok_or_else(|| reject("missing finality point"))?;
        let ledger = Gd08LedgerV3::from_rows(binding, cadence, checkpoint.ledger, header, store)?;
        let mut beside: BTreeMap<BlockId, CutBlockV3> = checkpoint
            .blocks
            .into_iter()
            .filter(|block| !block.is_below() && block.id != point)
            .map(|block| (block.id.clone(), block))
            .collect();
        let mut chain = Self {
            binding,
            profile,
            index,
            bodies: BTreeMap::new(),
            tip: point.clone(),
            tip_totals: ledger.totals(),
            ledger: ledger.clone(),
            at: point.clone(),
            lost: false,
            base: (point.clone(), ledger),
            changes: BTreeMap::new(),
            retained: VecDeque::new(),
            max_retained: RETAINED_CHANGES,
        };
        for block in later {
            let known = beside.remove(&block.hash);
            if known.is_some() || block.hash == point {
                // Not accepted again, so check here that the body belongs to its ID.
                check_stored_body_v3(&block, binding)?;
            }
            if block.hash == point {
                chain.bodies.insert(point.clone(), block);
            } else if let Some(known) = known {
                chain.index.push_cut(&known)?;
                chain.bodies.insert(block.hash.clone(), block);
            } else {
                chain.accept(&block)?;
            }
        }
        if !beside.is_empty() || !chain.bodies.contains_key(&point) {
            return Err(reject("checkpoint without all its bodies"));
        }
        Ok(chain)
    }
}

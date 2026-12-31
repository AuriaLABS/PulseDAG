//! Accepted native v3 history: GHOSTDAG index, bodies and GD-08 ledger together
//! (#1410, #1466).
//!
//! [`Gd08ChainV3::accept`] is the only way in. It checks the header against its own
//! past, the PulseHash proof, the complete body and the state root of the block's own
//! view, also for side blocks, before anything becomes visible. The selected tip follows
//! GD-04.
//!
//! There is one ledger. It moves to the selected parent of the block in hand, undoing and
//! repeating the changes of the blocks in between, and stays there until somebody needs
//! another state. A side block or a reorganization therefore costs what the blocks since
//! the fork changed, and not the size of the state. The blocks of a long branch, as they
//! arrive after a partition, pay for that way once and not each.
//!
//! This is an in-memory state machine. The caller owes the local clock check, startup
//! authentication, durable publication and the writer lock. Bodies and authorization
//! provenance are kept in full, so pruning is still required before long runs.
//!
//! No runtime, RPC, P2P or startup path calls this module yet.

use std::collections::{BTreeMap, VecDeque};

use crate::{
    block_envelope_v3::{
        inspect_dormant_native_hybrid_witness_root_v3, BlockEnvelopeV3,
        DormantNativeHybridBodyBudgetV3,
    },
    errors::PulseError,
    gd08_ledger_v3::{Gd08LedgerV3, Gd08PlacedBlockV3, Gd08TotalsV3, Gd08UndoV3},
    ghostdag_index_v3::{GhostdagIndexV3, FINALITY_DEPTH_V3, GHOSTDAG_K_V3, MERGE_DEPTH_V3},
    header_v3::{compute_block_hash_v3, BlockHeaderV3},
    monetary_v3::{MonetaryCadenceSegment, PRODUCTION_CADENCE_V3},
    native_gd08_order_kernel_v3::DormantGd08Role,
    pow_v3::pulsehash_cpu_study::CpuProfile,
    protocol::BLOCK_HEADER_VERSION_V3,
    tx_v3::ChainBindingV3,
    types::{BlockId, StateRoot, Transaction},
};

/// Accepted blocks whose changes are retained. This only bounds memory and the cost of
/// deep moves, never a result: the ledger is replayed from `base` if a change is gone.
/// A checkpoint goes back to the finality point, so its distance must be covered also
/// with some blocks beside the selected chain.
const RETAINED_CHANGES: usize = (FINALITY_DEPTH_V3 + MERGE_DEPTH_V3) as usize;

fn reject(reason: impl Into<String>) -> PulseError {
    PulseError::InvalidBlock(format!("GD-08 chain: {}", reason.into()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gd08AcceptanceV3 {
    pub block: BlockId,
    /// The block is now the selected tip.
    pub selected: bool,
    /// The selected chain switched branches instead of being extended.
    pub reorganized: bool,
    /// Totals of the selected tip after this block.
    pub totals: Gd08TotalsV3,
}

pub struct Gd08ChainV3<'a> {
    binding: &'a ChainBindingV3,
    profile: &'a CpuProfile,
    index: GhostdagIndexV3,
    bodies: BTreeMap<BlockId, BlockEnvelopeV3>,
    tip: BlockId,
    tip_totals: Gd08TotalsV3,
    ledger: Gd08LedgerV3<'a>,
    /// The accepted block whose state the ledger holds, not always the tip.
    at: BlockId,
    /// Set if the ledger could not reach an accepted block. Then every operation is
    /// refused.
    lost: bool,
    /// Where a replay starts: genesis or the last cut.
    base: (BlockId, Gd08LedgerV3<'a>),
    /// How each recent block changes the ledger of its selected parent, by position.
    /// They undo the changes of `at` and its selected ancestors, and repeat the others.
    changes: BTreeMap<BlockId, Vec<Gd08UndoV3>>,
    /// The keys of `changes`, oldest first.
    retained: VecDeque<BlockId>,
    max_retained: usize,
}

mod checkpoint;
pub use checkpoint::{
    check_stored_body_v3, gd08_manifest_digest_v3, Gd08CheckpointV3, Gd08CutV3, ProvenanceStoreV3,
};

impl<'a> Gd08ChainV3<'a> {
    pub fn new(
        binding: &'a ChainBindingV3,
        profile: &'a CpuProfile,
        genesis: &BlockEnvelopeV3,
    ) -> Result<Self, PulseError> {
        Self::with_parameters(
            binding,
            profile,
            genesis,
            GHOSTDAG_K_V3,
            &PRODUCTION_CADENCE_V3,
        )
    }

    /// Merge and finality depth of a trial. A node always uses [`Self::new`].
    #[doc(hidden)]
    pub fn new_with_depths(
        binding: &'a ChainBindingV3,
        profile: &'a CpuProfile,
        genesis: &BlockEnvelopeV3,
        depths: (u64, u64),
    ) -> Result<Self, PulseError> {
        let mut chain = Self::new(binding, profile, genesis)?;
        chain.index.set_depth(depths.0, depths.1);
        Ok(chain)
    }

    fn with_parameters(
        binding: &'a ChainBindingV3,
        profile: &'a CpuProfile,
        genesis: &BlockEnvelopeV3,
        k: usize,
        cadence: &'a [MonetaryCadenceSegment],
    ) -> Result<Self, PulseError> {
        if profile.chain_id() != binding.chain_id() {
            return Err(reject("proof profile belongs to another chain"));
        }
        let ledger = Gd08LedgerV3::from_genesis_with_cadence(binding, genesis, cadence)?;
        ledger.require_state_root(&genesis.header)?;
        Ok(Self {
            binding,
            profile,
            index: GhostdagIndexV3::new(binding.chain_id(), &genesis.header, k)?,
            bodies: BTreeMap::from([(genesis.hash.clone(), genesis.clone())]),
            tip: genesis.hash.clone(),
            tip_totals: ledger.totals(),
            ledger: ledger.clone(),
            at: genesis.hash.clone(),
            lost: false,
            base: (genesis.hash.clone(), ledger),
            changes: BTreeMap::new(),
            retained: VecDeque::new(),
            max_retained: RETAINED_CHANGES,
        })
    }

    pub fn index(&self) -> &GhostdagIndexV3 {
        &self.index
    }

    pub fn body(&self, id: &str) -> Option<&BlockEnvelopeV3> {
        self.bodies.get(id)
    }

    /// Monetary state of the selected tip. The ledger moves there first; see
    /// [`Self::tip_state`] for the root and the totals alone.
    pub fn ledger(&mut self) -> Result<&Gd08LedgerV3<'a>, PulseError> {
        let tip = self.tip.clone();
        self.move_to(&tip)?;
        Ok(&self.ledger)
    }

    /// State root and totals of the selected tip.
    pub fn tip_state(&self) -> Result<(&StateRoot, Gd08TotalsV3), PulseError> {
        self.usable()?;
        let body = self
            .bodies
            .get(&self.tip)
            .ok_or_else(|| reject("missing accepted body"))?;
        // Checked against the ledger before the block was accepted.
        Ok((&body.header.state_root, self.tip_totals))
    }

    fn usable(&self) -> Result<(), PulseError> {
        if self.lost {
            return Err(reject("state requires a full replay"));
        }
        Ok(())
    }

    /// Validate and accept one block whose parents are already accepted. On error the
    /// accepted history, tip and ledger are the same as before.
    pub fn accept(&mut self, block: &BlockEnvelopeV3) -> Result<Gd08AcceptanceV3, PulseError> {
        self.usable()?;
        if block.chain_id != self.binding.chain_id() {
            return Err(PulseError::ChainIdMismatch);
        }
        let id = self.index.insert(self.profile, &block.header)?;
        let extends = self.index.selected_parent(&id) == Some(self.tip.as_str());
        let evaluated = if id == block.hash {
            self.evaluate(block)
        } else {
            Err(reject("block hash mismatch"))
        };
        if let Err(error) = evaluated {
            self.index.undo_insert(&id, &self.tip)?;
            return Err(error);
        }
        self.bodies.insert(id.clone(), block.clone());
        let selected = self.index.selected_tip() == id;
        if selected {
            self.tip = id.clone();
            self.tip_totals = self.ledger.totals();
            self.index.settle();
        }
        Ok(Gd08AcceptanceV3 {
            block: id,
            selected,
            reorganized: selected && !extends,
            totals: self.tip_totals,
        })
    }

    /// Derive an unsolved block on the given accepted parents. Its hash is empty and its
    /// nonce zero; a solved block must still go through [`Self::accept`].
    pub fn draft(
        &mut self,
        parents: Vec<BlockId>,
        timestamp_ns: u64,
        transactions: Vec<Transaction>,
    ) -> Result<BlockEnvelopeV3, PulseError> {
        self.build(parents, timestamp_ns, |_| Ok(transactions))
    }

    /// Like [`Self::draft`], with the candidates that settle after everything these
    /// parents merge. See [`Gd08LedgerV3::compose_body`].
    pub fn compose(
        &mut self,
        parents: Vec<BlockId>,
        timestamp_ns: u64,
        claim: Transaction,
        candidates: &[Transaction],
    ) -> Result<BlockEnvelopeV3, PulseError> {
        self.build(parents, timestamp_ns, |past| {
            past.compose_body(claim, candidates)
        })
    }

    /// `body` receives the ledger after the whole past of the new block.
    fn build(
        &mut self,
        mut parents: Vec<BlockId>,
        timestamp_ns: u64,
        body: impl FnOnce(&Gd08LedgerV3<'a>) -> Result<Vec<Transaction>, PulseError>,
    ) -> Result<BlockEnvelopeV3, PulseError> {
        self.usable()?;
        parents.sort_unstable();
        let template = self.index.template(&parents, timestamp_ns)?;
        // Placeholder roots. Neither the order of the past nor any live output depends
        // on this block's own hash.
        let header = BlockHeaderV3 {
            version: BLOCK_HEADER_VERSION_V3,
            parents,
            timestamp_ns,
            difficulty: template.expected_bits,
            nonce: 0,
            merkle_root: "00".repeat(32),
            state_root: "00".repeat(32),
            blue_score: template.blue_score,
            height: template.height,
        };
        let id = self.index.insert_unsolved(&header)?;
        let built = self.build_indexed(&id, header, &template.selected_parent, body);
        self.index.undo_insert(&id, &self.tip)?;
        built
    }

    /// `id` names the indexed placeholder of `header`.
    fn build_indexed(
        &mut self,
        id: &str,
        mut header: BlockHeaderV3,
        selected_parent: &str,
        body: impl FnOnce(&Gd08LedgerV3<'a>) -> Result<Vec<Transaction>, PulseError>,
    ) -> Result<BlockEnvelopeV3, PulseError> {
        self.move_to(selected_parent)?;
        let Self {
            index,
            bodies,
            ledger,
            binding,
            ..
        } = self;
        let mut tail = index
            .order_tail(id)
            .ok_or_else(|| reject("block is not indexed"))?;
        let own = tail.pop().ok_or_else(|| reject("empty order tail"))?;
        let mut changes = Vec::new();
        let built = place(ledger, index, bodies, &tail, &mut changes).and_then(|()| {
            let transactions = body(ledger)?;
            header.merkle_root = inspect_dormant_native_hybrid_witness_root_v3(
                &transactions,
                binding,
                DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS,
            )?;
            let mut block = BlockEnvelopeV3 {
                chain_id: binding.chain_id().to_owned(),
                hash: compute_block_hash_v3(&header, binding.chain_id())?,
                header,
                transactions,
            };
            let (_, change) = ledger.place(Gd08PlacedBlockV3 {
                envelope: &block,
                role: own.1,
                in_past: &|ancestor| index.in_view(ancestor, id),
            })?;
            changes.push(change);
            block.header.state_root = ledger.state_root();
            block.hash.clear();
            Ok(block)
        });
        undo(ledger, changes);
        built
    }

    /// Check the body and root of an indexed block in its own view. On success the
    /// ledger stays there.
    fn evaluate(&mut self, block: &BlockEnvelopeV3) -> Result<(), PulseError> {
        let parent = self
            .index
            .selected_parent(&block.hash)
            .ok_or_else(|| reject("missing selected parent"))?
            .to_owned();
        self.move_to(&parent)?;
        let changes = self.place_tail(block)?;
        if let Err(error) = self.ledger.require_state_root(&block.header) {
            undo(&mut self.ledger, changes);
            return Err(error);
        }
        self.remember_step(block.hash.clone(), changes);
        Ok(())
    }

    /// Apply the order tail to the selected parent's ledger. The caller must undo
    /// the returned changes or commit them with `remember_step`.
    fn place_tail(&mut self, block: &BlockEnvelopeV3) -> Result<Vec<Gd08UndoV3>, PulseError> {
        let id = &block.hash;
        let mut tail = self
            .index
            .order_tail(id)
            .ok_or_else(|| reject("block is not indexed"))?;
        let own = tail.pop().ok_or_else(|| reject("empty order tail"))?;
        let mut changes = Vec::new();
        let placed = place(
            &mut self.ledger,
            &self.index,
            &self.bodies,
            &tail,
            &mut changes,
        )
        .and_then(|()| {
            self.ledger.place(Gd08PlacedBlockV3 {
                envelope: block,
                role: own.1,
                in_past: &|ancestor| self.index.in_view(ancestor, id),
            })
        });
        match placed {
            Ok((_, change)) => changes.push(change),
            Err(error) => {
                undo(&mut self.ledger, changes);
                return Err(error);
            }
        }
        Ok(changes)
    }

    /// Only accepted blocks may displace a retained change.
    fn remember_step(&mut self, id: BlockId, changes: Vec<Gd08UndoV3>) {
        self.at = id.clone();
        if self.changes.insert(id.clone(), changes).is_none() {
            self.retained.push_back(id);
        }
        if self.retained.len() > self.max_retained {
            if let Some(oldest) = self.retained.pop_front() {
                self.changes.remove(&oldest);
            }
        }
    }

    /// Move the ledger to the state of an accepted block.
    fn move_to(&mut self, target: &str) -> Result<(), PulseError> {
        self.usable()?;
        let moved = self.walk_to(target);
        // Every block on the way was accepted before.
        self.lost = moved.is_err();
        moved
    }

    fn walk_to(&mut self, target: &str) -> Result<(), PulseError> {
        let mut path = Vec::new();
        let mut next = target.to_owned();
        while next != self.at {
            if self.height(&self.at)? < self.height(&next)? {
                let parent = self.selected_parent(&next)?;
                path.push(std::mem::replace(&mut next, parent));
                continue;
            }
            let parent = self.selected_parent(&self.at)?;
            if let Some(changes) = self.changes.get_mut(&self.at) {
                *changes = undo(&mut self.ledger, std::mem::take(changes));
                self.at = parent;
            } else {
                self.ledger = self.base.1.clone();
                self.at = self.base.0.clone();
                self.changes.clear();
                self.retained.clear();
            }
        }
        while let Some(id) = path.pop() {
            if let Some(changes) = self.changes.get_mut(&id) {
                let ledger = &mut self.ledger;
                let again = std::mem::take(changes).into_iter();
                *changes = again.map(|change| ledger.swap(change)).collect();
                self.at = id;
            } else {
                let block = self
                    .bodies
                    .get(&id)
                    .cloned()
                    .ok_or_else(|| reject("missing accepted body"))?;
                let changes = self.place_tail(&block)?;
                self.remember_step(id, changes);
            }
        }
        Ok(())
    }

    fn height(&self, id: &str) -> Result<u64, PulseError> {
        self.index
            .header(id)
            .map(|header| header.height)
            .ok_or_else(|| reject("block is not indexed"))
    }

    fn selected_parent(&self, id: &str) -> Result<BlockId, PulseError> {
        self.index
            .selected_parent(id)
            .map(str::to_owned)
            .ok_or_else(|| reject("selected chain does not reach its base"))
    }
}

/// Apply accepted blocks in order. `changes` gets one entry for each applied block, also
/// if a later one fails.
fn place(
    ledger: &mut Gd08LedgerV3<'_>,
    index: &GhostdagIndexV3,
    bodies: &BTreeMap<BlockId, BlockEnvelopeV3>,
    blocks: &[(&str, DormantGd08Role)],
    changes: &mut Vec<Gd08UndoV3>,
) -> Result<(), PulseError> {
    for (id, role) in blocks {
        let envelope = bodies
            .get(*id)
            .ok_or_else(|| reject("missing merged body"))?;
        let (_, change) = ledger.place(Gd08PlacedBlockV3 {
            envelope,
            role: *role,
            in_past: &|ancestor| index.in_view(ancestor, id),
        })?;
        changes.push(change);
    }
    Ok(())
}

/// Undo the newest changes, given by position. The result repeats them, by position too.
fn undo(ledger: &mut Gd08LedgerV3<'_>, changes: Vec<Gd08UndoV3>) -> Vec<Gd08UndoV3> {
    let mut again: Vec<_> = changes
        .into_iter()
        .rev()
        .map(|change| ledger.swap(change))
        .collect();
    again.reverse();
    again
}

#[cfg(test)]
#[path = "gd08_chain_v3/checkpoint_tests.rs"]
mod checkpoint_tests;
#[cfg(test)]
#[path = "gd08_chain_v3/tests.rs"]
pub(crate) mod tests;

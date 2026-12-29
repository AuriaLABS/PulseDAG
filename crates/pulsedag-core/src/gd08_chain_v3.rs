//! Accepted native v3 history: GHOSTDAG index, bodies and GD-08 ledger together
//! (#1410, #1466).
//!
//! [`Gd08ChainV3::accept`] is the only way in. It checks the header against its own
//! past, the PulseHash proof, the complete body and the state root of the block's own
//! view, also for side blocks, before anything becomes visible. The selected tip follows
//! GD-04. Extending it applies one order tail; a reorganization starts from the nearest
//! retained ledger on the new selected chain.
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
    gd08_ledger_v3::{Gd08LedgerV3, Gd08PlacedBlockV3, Gd08TotalsV3},
    ghostdag_index_v3::{GhostdagIndexV3, GHOSTDAG_K_V3},
    header_v3::{compute_block_hash_v3, BlockHeaderV3},
    monetary_v3::{MonetaryCadenceSegment, PRODUCTION_CADENCE_V3},
    native_gd08_order_kernel_v3::DormantGd08Role,
    pow_v3::pulsehash_cpu_study::CpuProfile,
    protocol::BLOCK_HEADER_VERSION_V3,
    tx_v3::ChainBindingV3,
    types::{BlockId, Transaction},
};

/// Selected-chain blocks between retained ledgers, and how many are retained besides
/// genesis. They only bound the cost of a reorganization, never its result.
const CHECKPOINT_INTERVAL: usize = 64;
const RETAINED_CHECKPOINTS: usize = 4;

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
    /// Ledger of `tip`. Only absent after an internal rebuild failure, and
    /// then every operation is refused.
    ledger: Option<Gd08LedgerV3<'a>>,
    genesis: (BlockId, Gd08LedgerV3<'a>),
    checkpoints: VecDeque<(BlockId, Gd08LedgerV3<'a>)>,
    since_checkpoint: usize,
}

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
            ledger: Some(ledger.clone()),
            genesis: (genesis.hash.clone(), ledger),
            checkpoints: VecDeque::new(),
            since_checkpoint: 0,
        })
    }

    pub fn index(&self) -> &GhostdagIndexV3 {
        &self.index
    }

    pub fn body(&self, id: &str) -> Option<&BlockEnvelopeV3> {
        self.bodies.get(id)
    }

    /// Monetary state of the selected tip.
    pub fn ledger(&self) -> Result<&Gd08LedgerV3<'a>, PulseError> {
        self.ledger
            .as_ref()
            .ok_or_else(|| reject("state requires a full replay"))
    }

    /// Validate and accept one block whose parents are already accepted. On error the
    /// accepted history, tip and ledger are the same as before.
    pub fn accept(&mut self, block: &BlockEnvelopeV3) -> Result<Gd08AcceptanceV3, PulseError> {
        self.ledger()?;
        if block.chain_id != self.binding.chain_id() {
            return Err(PulseError::ChainIdMismatch);
        }
        let id = self.index.insert(self.profile, &block.header)?;
        let extends = self.index.selected_parent(&id) == Some(self.tip.as_str());
        let evaluated = if id == block.hash {
            self.evaluate(block, extends)
        } else {
            Err(reject("block hash mismatch"))
        };
        let next = match evaluated {
            Ok(next) => next,
            Err(error) => {
                self.index.undo_insert(&id, &self.tip)?;
                if self.ledger.is_none() {
                    // The tip's ledger was consumed by the refused block.
                    self.ledger = Some(self.ledger_at(&self.tip)?);
                }
                return Err(error);
            }
        };
        self.bodies.insert(id.clone(), block.clone());
        let selected = self.index.selected_tip() == id;
        if selected {
            self.since_checkpoint += 1;
            if !extends || self.since_checkpoint >= CHECKPOINT_INTERVAL {
                self.since_checkpoint = 0;
                self.checkpoints.push_back((id.clone(), next.clone()));
                if self.checkpoints.len() > RETAINED_CHECKPOINTS {
                    self.checkpoints.pop_front();
                }
            }
            self.ledger = Some(next);
            self.tip = id.clone();
        }
        Ok(Gd08AcceptanceV3 {
            block: id,
            selected,
            reorganized: selected && !extends,
            totals: self.ledger()?.totals(),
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
        &self,
        id: &str,
        mut header: BlockHeaderV3,
        selected_parent: &str,
        body: impl FnOnce(&Gd08LedgerV3<'a>) -> Result<Vec<Transaction>, PulseError>,
    ) -> Result<BlockEnvelopeV3, PulseError> {
        let mut tail = self
            .index
            .order_tail(id)
            .ok_or_else(|| reject("block is not indexed"))?;
        let own = tail.pop().ok_or_else(|| reject("empty order tail"))?;
        let past = self.apply_accepted(tail, self.ledger_at(selected_parent)?)?;
        let transactions = body(&past)?;
        header.merkle_root = inspect_dormant_native_hybrid_witness_root_v3(
            &transactions,
            self.binding,
            DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS,
        )?;
        let mut block = BlockEnvelopeV3 {
            chain_id: self.binding.chain_id().to_owned(),
            hash: compute_block_hash_v3(&header, self.binding.chain_id())?,
            header,
            transactions,
        };
        let (ledger, _) = past.apply(Gd08PlacedBlockV3 {
            envelope: &block,
            role: own.1,
            in_past: &|ancestor| self.index.is_strict_ancestor(ancestor, id),
        })?;
        block.header.state_root = ledger.state_root()?;
        block.hash.clear();
        Ok(block)
    }

    fn evaluate(
        &mut self,
        block: &BlockEnvelopeV3,
        extends: bool,
    ) -> Result<Gd08LedgerV3<'a>, PulseError> {
        let parent = if extends {
            self.ledger
                .take()
                .ok_or_else(|| reject("state requires a full replay"))
        } else {
            let parent = self
                .index
                .selected_parent(&block.hash)
                .ok_or_else(|| reject("missing selected parent"))?;
            self.ledger_at(parent)
        };
        let ledger = self.tail_ledger(block, parent)?;
        ledger.require_state_root(&block.header)?;
        Ok(ledger)
    }

    /// Apply the order tail of an indexed block to its selected parent's ledger.
    fn tail_ledger(
        &self,
        block: &BlockEnvelopeV3,
        parent: Result<Gd08LedgerV3<'a>, PulseError>,
    ) -> Result<Gd08LedgerV3<'a>, PulseError> {
        let parent = parent?;
        let mut tail = self
            .index
            .order_tail(&block.hash)
            .ok_or_else(|| reject("block is not indexed"))?;
        let (id, role) = tail.pop().ok_or_else(|| reject("empty order tail"))?;
        let (ledger, _) = self
            .apply_accepted(tail, parent)?
            .apply(Gd08PlacedBlockV3 {
                envelope: block,
                role,
                in_past: &|ancestor| self.index.is_strict_ancestor(ancestor, id),
            })?;
        Ok(ledger)
    }

    /// Apply accepted blocks in order.
    fn apply_accepted(
        &self,
        blocks: Vec<(&str, DormantGd08Role)>,
        mut ledger: Gd08LedgerV3<'a>,
    ) -> Result<Gd08LedgerV3<'a>, PulseError> {
        for (id, role) in blocks {
            let envelope = self
                .bodies
                .get(id)
                .ok_or_else(|| reject("missing merged body"))?;
            (ledger, _) = ledger.apply(Gd08PlacedBlockV3 {
                envelope,
                role,
                in_past: &|ancestor| self.index.is_strict_ancestor(ancestor, id),
            })?;
        }
        Ok(ledger)
    }

    /// Ledger of any accepted block, replayed from the nearest retained one below it.
    fn ledger_at(&self, id: &str) -> Result<Gd08LedgerV3<'a>, PulseError> {
        let mut path = Vec::new();
        let mut current = id;
        let mut ledger = loop {
            if current == self.genesis.0 {
                break self.genesis.1.clone();
            }
            if let (Some(ledger), true) = (&self.ledger, current == self.tip) {
                break ledger.clone();
            }
            if let Some((_, ledger)) = self.checkpoints.iter().find(|(at, _)| at == current) {
                break ledger.clone();
            }
            path.push(current);
            current = self
                .index
                .selected_parent(current)
                .ok_or_else(|| reject("selected chain does not reach genesis"))?;
        };
        for id in path.into_iter().rev() {
            let block = self
                .bodies
                .get(id)
                .ok_or_else(|| reject("missing accepted body"))?;
            ledger = self.tail_ledger(block, Ok(ledger))?;
        }
        Ok(ledger)
    }
}

#[cfg(test)]
#[path = "gd08_chain_v3/tests.rs"]
pub(crate) mod tests;

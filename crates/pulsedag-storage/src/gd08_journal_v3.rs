//! Durable accepted-state writer for native v3 GD-08, rule 6 (#1410, #1466).
//!
//! One owner serializes validation, synchronous persistence and publication. Every
//! accepted block, on the selected chain or beside it, is one generation: its body and
//! the head that commits to tip, totals and state root go to disk in the same synced
//! batch. Readers can only see a state that is already on disk.
//!
//! Opening replays every stored body through [`Gd08ChainV3::accept`] and compares the
//! head, so stored monetary values are evidence and never an input. There is no repair
//! and no partial recovery.
//!
//! Opening is a full replay and bodies are never pruned: a signed checkpoint and a
//! pruning rule are still required for long runs. The caller owes the local clock
//! check. Only the feature-gated GD-08 study uses this writer: mining work in
//! `pulsedag-rpc` and the study node of `pulsedagd`.

use std::{
    path::Path,
    sync::{Mutex, MutexGuard},
};

use pulsedag_core::{
    block_envelope_v3::BlockEnvelopeV3,
    gd08_chain_v3::{Gd08AcceptanceV3, Gd08ChainV3},
    gd08_ledger_v3::{Gd08LedgerV3, Gd08TotalsV3},
    ghostdag_index_v3::MiningParentsV3,
    pow_v3::pulsehash_cpu_study::CpuProfile,
    pulsehash_startup_study::AuthenticatedD8Startup,
    tx_v3::ChainBindingV3,
    types::{BlockId, Transaction},
};
use rocksdb::{IteratorMode, Options, WriteBatch, WriteOptions, DB};
use serde::Serialize;

use crate::MAX_NATIVE_V3_ENVELOPE_RESTORE_RECORD_BYTES;

const STORE: &str = "native-v3-gd08-journal-v1.rocksdb";
const SCHEMA: &str = "pulsedag-native-v3-gd08-journal-v1";
const HEAD_KEY: &[u8] = b"head";

fn message(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn body_key(generation: u64) -> String {
    format!("body/{generation:016x}")
}

fn encode_body(block: &BlockEnvelopeV3) -> Result<Vec<u8>, String> {
    let bytes = serde_json::to_vec(block).map_err(message)?;
    if bytes.len() > MAX_NATIVE_V3_ENVELOPE_RESTORE_RECORD_BYTES {
        return Err("block exceeds the storage record limit".into());
    }
    Ok(bytes)
}

/// Exact accepted state a proposal was built on. A side block changes the generation
/// but not necessarily the tip; both must still match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gd08BaseV3 {
    pub generation: u64,
    pub tip: BlockId,
    pub state_root: String,
    pub totals: Gd08TotalsV3,
}

#[derive(Serialize)]
struct HeadRecord<'r> {
    schema: &'static str,
    /// Complete authenticated startup payload: algorithm, work rule, configuration,
    /// chain and genesis.
    startup_pin: String,
    generation: u64,
    tip: &'r str,
    state_root: &'r str,
    score: u64,
    issued: u64,
    reserved: u64,
    balance: u64,
    fees: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Gd08JournalError {
    /// The accepted state moved on. Nothing was evaluated or written.
    Stale,
    /// A parent is not accepted here. Nothing was evaluated or written.
    MissingParent,
    /// The block leaves the selected chain below the finality point of this node. It may
    /// be valid for others. Nothing was evaluated or written.
    BelowFinality,
    /// The block or draft is invalid. Nothing was written.
    Rejected(String),
    /// Storage failed or differs from the published state. The writer refuses all
    /// further work until it is reopened.
    Unavailable(String),
}

struct State<'a> {
    chain: Gd08ChainV3<'a>,
    generation: u64,
    /// Accepted blocks by generation, without genesis. Parents always come first.
    order: Vec<BlockId>,
    head: Vec<u8>,
}

impl State<'_> {
    fn base(&self) -> Result<Gd08BaseV3, String> {
        let (state_root, totals) = self.chain.tip_state().map_err(message)?;
        Ok(Gd08BaseV3 {
            generation: self.generation,
            tip: self.chain.index().selected_tip().to_owned(),
            state_root: state_root.clone(),
            totals,
        })
    }

    fn encode_head(&self, pin: &[u8]) -> Result<Vec<u8>, String> {
        let base = self.base()?;
        serde_json::to_vec(&HeadRecord {
            schema: SCHEMA,
            startup_pin: hex::encode(pin),
            generation: base.generation,
            tip: &base.tip,
            state_root: &base.state_root,
            score: base.totals.score,
            issued: base.totals.issued,
            reserved: base.totals.reserved,
            balance: base.totals.balance,
            fees: base.totals.fees,
        })
        .map_err(message)
    }
}

pub struct Gd08JournalV3<'a> {
    db: DB,
    pin: Vec<u8>,
    binding: &'a ChainBindingV3,
    state: Mutex<Option<State<'a>>>,
}

impl<'a> Gd08JournalV3<'a> {
    /// Start a new history. Never initializes over an existing directory.
    pub fn create(
        path: &Path,
        startup: &'a AuthenticatedD8Startup<'_>,
        profile: &'a CpuProfile,
        genesis: &BlockEnvelopeV3,
    ) -> Result<Self, String> {
        let state = Self::opening(startup, profile, genesis)?;
        std::fs::create_dir(path).map_err(message)?;
        let mut options = Options::default();
        options.create_if_missing(true);
        options.set_error_if_exists(true);
        let db = DB::open(&options, path.join(STORE)).map_err(message)?;
        write(&db, None, &state.head)?;
        Ok(Self {
            db,
            pin: startup.payload().to_vec(),
            binding: startup.binding(),
            state: Mutex::new(Some(state)),
        })
    }

    /// Reopen by replaying every stored body and comparing the complete keyspace.
    pub fn open(
        path: &Path,
        startup: &'a AuthenticatedD8Startup<'_>,
        profile: &'a CpuProfile,
        genesis: &BlockEnvelopeV3,
    ) -> Result<Self, String> {
        let mut state = Self::opening(startup, profile, genesis)?;
        let store = path.join(STORE);
        if !store.is_dir() {
            return Err("GD-08 journal is missing".into());
        }
        let db = DB::open(&Options::default(), store).map_err(message)?;
        let mut stored_head = None;
        for row in db.iterator(IteratorMode::Start) {
            let (key, value) = row.map_err(message)?;
            if key.as_ref() == HEAD_KEY {
                stored_head = Some(value);
                continue;
            }
            // Keys sort by generation, so a gap or foreign key fails here.
            let generation = state.generation + 1;
            if key.as_ref() != body_key(generation).as_bytes() {
                return Err("unexpected GD-08 journal row".into());
            }
            if value.len() > MAX_NATIVE_V3_ENVELOPE_RESTORE_RECORD_BYTES {
                return Err("oversized GD-08 journal body".into());
            }
            let block: BlockEnvelopeV3 = serde_json::from_slice(&value).map_err(message)?;
            if encode_body(&block)?.as_slice() != value.as_ref() {
                return Err("noncanonical GD-08 journal body".into());
            }
            let receipt = state.chain.accept(&block).map_err(message)?;
            state.order.push(receipt.block);
            state.generation = generation;
        }
        let ledger = state.chain.ledger().map_err(message)?;
        ledger.audit().map_err(message)?;
        state.head = state.encode_head(startup.payload())?;
        if stored_head.as_deref() != Some(state.head.as_slice()) {
            return Err("GD-08 journal head differs from replay".into());
        }
        Ok(Self {
            db,
            pin: startup.payload().to_vec(),
            binding: startup.binding(),
            state: Mutex::new(Some(state)),
        })
    }

    fn opening(
        startup: &'a AuthenticatedD8Startup<'_>,
        profile: &'a CpuProfile,
        genesis: &BlockEnvelopeV3,
    ) -> Result<State<'a>, String> {
        if !startup.counts_blue_blocks() {
            return Err("GD-08 requires the work rules that count blue blocks".into());
        }
        let chain = Gd08ChainV3::new(startup.binding(), profile, genesis).map_err(message)?;
        let mut state = State {
            chain,
            generation: 0,
            order: Vec::new(),
            head: Vec::new(),
        };
        state.head = state.encode_head(startup.payload())?;
        Ok(state)
    }

    /// The published accepted state.
    pub fn base(&self) -> Result<Gd08BaseV3, Gd08JournalError> {
        let state = self.lock()?;
        published(&state)?
            .base()
            .map_err(Gd08JournalError::Unavailable)
    }

    /// The accepted state and the parents that local work should build on it, read
    /// together. Pass both to [`Self::draft`], which refuses them once they are stale.
    pub fn mining_parents(
        &self,
        now_ns: u64,
    ) -> Result<(Gd08BaseV3, MiningParentsV3), Gd08JournalError> {
        let guard = self.lock()?;
        let state = published(&guard)?;
        let base = state.base().map_err(Gd08JournalError::Unavailable)?;
        state
            .chain
            .index()
            .mining_parents(now_ns)
            .map(|parents| (base, parents))
            .map_err(|error| Gd08JournalError::Rejected(message(error)))
    }

    /// Build unsolved work on exactly the state named by `base`.
    pub fn draft(
        &self,
        base: &Gd08BaseV3,
        parents: Vec<BlockId>,
        timestamp_ns: u64,
        transactions: Vec<Transaction>,
    ) -> Result<BlockEnvelopeV3, Gd08JournalError> {
        let mut guard = self.lock()?;
        self.require_base(&guard, base)?;
        guard
            .as_mut()
            .ok_or_else(unavailable)?
            .chain
            .draft(parents, timestamp_ns, transactions)
            .map_err(|error| Gd08JournalError::Rejected(message(error)))
    }

    /// Like [`Self::draft`], with the candidates that settle in this block. Those that
    /// do not are left out. See `Gd08LedgerV3::compose_body`.
    pub fn compose(
        &self,
        base: &Gd08BaseV3,
        parents: Vec<BlockId>,
        timestamp_ns: u64,
        claim: Transaction,
        candidates: &[Transaction],
    ) -> Result<BlockEnvelopeV3, Gd08JournalError> {
        let mut guard = self.lock()?;
        self.require_base(&guard, base)?;
        guard
            .as_mut()
            .ok_or_else(unavailable)?
            .chain
            .compose(parents, timestamp_ns, claim, candidates)
            .map_err(|error| Gd08JournalError::Rejected(message(error)))
    }

    /// Read the published base and the selected tip's ledger under one writer lock.
    /// The callback must not reenter the journal.
    pub fn read_with_base<R>(
        &self,
        read: impl FnOnce(u64, &Gd08LedgerV3<'a>) -> R,
    ) -> Result<(Gd08BaseV3, R), Gd08JournalError> {
        let mut guard = self.lock()?;
        let state = guard.as_mut().ok_or_else(unavailable)?;
        let base = state.base().map_err(Gd08JournalError::Unavailable)?;
        let ledger = state
            .chain
            .ledger()
            .map_err(|error| Gd08JournalError::Unavailable(message(error)))?;
        let value = read(base.generation, ledger);
        Ok((base, value))
    }

    /// Read the monetary state of the selected tip with its generation, under the
    /// writer lock.
    pub fn read_ledger<R>(
        &self,
        read: impl FnOnce(u64, &Gd08LedgerV3<'a>) -> R,
    ) -> Result<R, Gd08JournalError> {
        let mut guard = self.lock()?;
        let state = guard.as_mut().ok_or_else(unavailable)?;
        let generation = state.generation;
        let ledger = state
            .chain
            .ledger()
            .map_err(|error| Gd08JournalError::Unavailable(message(error)))?;
        Ok(read(generation, ledger))
    }

    /// The current generation and up to `limit` blocks accepted after `since`, in the
    /// order of acceptance. A peer that takes them in this order never misses a parent.
    pub fn accepted_since(
        &self,
        since: u64,
        limit: usize,
    ) -> Result<(u64, Vec<BlockId>), Gd08JournalError> {
        let guard = self.lock()?;
        let state = published(&guard)?;
        let after = usize::try_from(since).unwrap_or(usize::MAX);
        let blocks = state.order.iter().skip(after).take(limit).cloned();
        Ok((state.generation, blocks.collect()))
    }

    /// Those of `ids` that are not accepted yet, in the given order.
    pub fn missing(&self, mut ids: Vec<BlockId>) -> Result<Vec<BlockId>, Gd08JournalError> {
        let guard = self.lock()?;
        let index = published(&guard)?.chain.index();
        ids.retain(|id| !index.contains(id));
        Ok(ids)
    }

    pub fn body(&self, id: &str) -> Result<Option<BlockEnvelopeV3>, Gd08JournalError> {
        let guard = self.lock()?;
        Ok(published(&guard)?.chain.body(id).cloned())
    }

    pub fn binding(&self) -> &'a ChainBindingV3 {
        self.binding
    }

    /// Accept a block from a peer. Its parents must already be accepted; it may extend,
    /// reorganize or stay beside the selected chain.
    pub fn accept(&self, block: &BlockEnvelopeV3) -> Result<Gd08AcceptanceV3, Gd08JournalError> {
        self.commit(None, block, write)
    }

    /// Accept locally mined work only if the state it was built on is still current.
    pub fn submit(
        &self,
        base: &Gd08BaseV3,
        block: &BlockEnvelopeV3,
    ) -> Result<Gd08AcceptanceV3, Gd08JournalError> {
        self.commit(Some(base), block, write)
    }

    fn commit(
        &self,
        base: Option<&Gd08BaseV3>,
        block: &BlockEnvelopeV3,
        persist: impl FnOnce(&DB, Option<(&str, &[u8])>, &[u8]) -> Result<(), String>,
    ) -> Result<Gd08AcceptanceV3, Gd08JournalError> {
        let mut guard = self.lock()?;
        if let Some(base) = base {
            self.require_base(&guard, base)?;
        }
        let index = published(&guard)?.chain.index();
        let parents = &block.header.parents;
        if !parents.iter().all(|parent| index.contains(parent)) {
            return Err(Gd08JournalError::MissingParent);
        }
        if index.avoids_finality(parents) {
            return Err(Gd08JournalError::BelowFinality);
        }
        // Taken before anything can fail: an early return or panic past this point
        // leaves the writer closed unless the state is explicitly put back.
        let mut state = guard.take().ok_or_else(unavailable)?;
        let stored = self
            .db
            .get(HEAD_KEY)
            .map_err(|error| Gd08JournalError::Unavailable(message(error)))?;
        if stored.as_ref() != Some(&state.head) {
            return Err(Gd08JournalError::Unavailable(
                "GD-08 journal head differs from the published state".into(),
            ));
        }
        let accepted = encode_body(block).and_then(|body| {
            let receipt = state.chain.accept(block).map_err(message)?;
            Ok((body, receipt))
        });
        let (body, receipt) = match accepted {
            Ok(accepted) => accepted,
            Err(error) => {
                *guard = Some(state);
                return Err(Gd08JournalError::Rejected(error));
            }
        };
        state.generation = state
            .generation
            .checked_add(1)
            .ok_or_else(|| Gd08JournalError::Unavailable("generation overflow".into()))?;
        state.head = state
            .encode_head(&self.pin)
            .map_err(Gd08JournalError::Unavailable)?;
        persist(
            &self.db,
            Some((&body_key(state.generation), &body)),
            &state.head,
        )
        .map_err(Gd08JournalError::Unavailable)?;
        state.order.push(receipt.block.clone());
        *guard = Some(state);
        Ok(receipt)
    }

    fn lock(&self) -> Result<MutexGuard<'_, Option<State<'a>>>, Gd08JournalError> {
        self.state
            .lock()
            .map_err(|_| Gd08JournalError::Unavailable("poisoned GD-08 writer".into()))
    }

    fn require_base(
        &self,
        state: &Option<State<'a>>,
        base: &Gd08BaseV3,
    ) -> Result<(), Gd08JournalError> {
        let current = published(state)?
            .base()
            .map_err(Gd08JournalError::Unavailable)?;
        if &current != base {
            return Err(Gd08JournalError::Stale);
        }
        Ok(())
    }
}

fn unavailable() -> Gd08JournalError {
    Gd08JournalError::Unavailable("GD-08 writer requires a replayed reopen".into())
}

fn published<'s, 'a>(state: &'s Option<State<'a>>) -> Result<&'s State<'a>, Gd08JournalError> {
    state.as_ref().ok_or_else(unavailable)
}

fn write(db: &DB, body: Option<(&str, &[u8])>, head: &[u8]) -> Result<(), String> {
    let mut batch = WriteBatch::default();
    if let Some((key, value)) = body {
        batch.put(key.as_bytes(), value);
    }
    batch.put(HEAD_KEY, head);
    let mut options = WriteOptions::default();
    options.set_sync(true);
    db.write_opt(batch, &options).map_err(message)
}

#[cfg(test)]
#[path = "gd08_journal_v3/tests.rs"]
mod tests;

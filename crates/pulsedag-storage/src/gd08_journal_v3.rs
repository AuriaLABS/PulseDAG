//! Durable accepted-state writer for native v3 GD-08, rule 6 (#1410, #1466).
//!
//! One owner serializes validation, synchronous persistence and publication. Every
//! accepted block, on the selected chain or beside it, is one generation: its body and
//! the head that commits to tip, totals and state root go to disk in the same synced
//! batch. Readers can only see a state that is already on disk.
//!
//! Without a checkpoint, opening replays every stored body through
//! [`Gd08ChainV3::accept`] and compares the head, so stored monetary values are evidence
//! and never an input. With one, see [`checkpoint`], it replays the blocks above the
//! finality point and compares the head in the same way. There is no repair and no
//! partial recovery.
//!
//! Bodies are never pruned from disk, so this node can serve its whole history. A new
//! node still replays everything: that needs a signed checkpoint. The caller owes the
//! local clock
//! check. Only the feature-gated GD-08 study uses this writer: mining work in
//! `pulsedag-rpc` and the study node of `pulsedagd`.

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
};

use pulsedag_core::{
    block_envelope_v3::BlockEnvelopeV3,
    errors::PulseError,
    gd08_chain_v3::{check_stored_body_v3, Gd08AcceptanceV3, Gd08ChainV3},
    gd08_ledger_v3::{Gd08LedgerV3, Gd08TotalsV3},
    ghostdag_index_v3::{MiningParentsV3, FINALITY_DEPTH_V3, MERGE_DEPTH_V3},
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

/// Merge and finality depth. Only trials use other values than the study's.
type Depths = (u64, u64);
const DEPTHS: Depths = (MERGE_DEPTH_V3, FINALITY_DEPTH_V3);

mod checkpoint;
use checkpoint::Manifest;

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

fn decode_body(bytes: &[u8]) -> Result<BlockEnvelopeV3, String> {
    if bytes.len() > MAX_NATIVE_V3_ENVELOPE_RESTORE_RECORD_BYTES {
        return Err("oversized GD-08 journal body".into());
    }
    let block: BlockEnvelopeV3 = serde_json::from_slice(bytes).map_err(message)?;
    if encode_body(&block)? != bytes {
        return Err("noncanonical GD-08 journal body".into());
    }
    Ok(block)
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
    /// Digest of the checkpoint manifest, if there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    checkpoint: Option<&'r str>,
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
    /// The generation of every block in `order`, also of those the chain forgot.
    known: BTreeMap<BlockId, u64>,
    genesis: BlockEnvelopeV3,
    checkpoint: Option<(Manifest, String)>,
    head: Vec<u8>,
}

impl State<'_> {
    fn is_accepted(&self, id: &str) -> bool {
        id == self.genesis.hash || self.known.contains_key(id)
    }

    /// The caller has accepted the block as the next generation.
    fn record(&mut self, id: BlockId) {
        self.known.insert(id.clone(), self.generation);
        self.order.push(id);
    }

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
            checkpoint: self.checkpoint.as_ref().map(|(_, digest)| digest.as_str()),
        })
        .map_err(message)
    }
}

pub struct Gd08JournalV3<'a> {
    db: Arc<DB>,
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
        Self::create_with(path, startup, profile, genesis, DEPTHS)
    }

    fn create_with(
        path: &Path,
        startup: &'a AuthenticatedD8Startup<'_>,
        profile: &'a CpuProfile,
        genesis: &BlockEnvelopeV3,
        depths: Depths,
    ) -> Result<Self, String> {
        let state = Self::opening(startup, profile, genesis, depths)?;
        std::fs::create_dir(path).map_err(message)?;
        let mut options = Options::default();
        options.create_if_missing(true);
        options.set_error_if_exists(true);
        let db = DB::open(&options, path.join(STORE)).map_err(message)?;
        write(&db, None, &state.head)?;
        Ok(Self {
            db: Arc::new(db),
            pin: startup.payload().to_vec(),
            binding: startup.binding(),
            state: Mutex::new(Some(state)),
        })
    }

    /// Reopen from this node's own checkpoint, or by replaying every stored body if there
    /// is none, and compare the head.
    pub fn open(
        path: &Path,
        startup: &'a AuthenticatedD8Startup<'_>,
        profile: &'a CpuProfile,
        genesis: &BlockEnvelopeV3,
    ) -> Result<Self, String> {
        Self::open_with(path, startup, profile, genesis, DEPTHS, false)
    }

    /// Reopen by replaying every stored body, also below a checkpoint, and compare the
    /// complete keyspace. The checkpoint must be what the replay gives.
    pub fn open_replayed(
        path: &Path,
        startup: &'a AuthenticatedD8Startup<'_>,
        profile: &'a CpuProfile,
        genesis: &BlockEnvelopeV3,
    ) -> Result<Self, String> {
        Self::open_with(path, startup, profile, genesis, DEPTHS, true)
    }

    fn open_with(
        path: &Path,
        startup: &'a AuthenticatedD8Startup<'_>,
        profile: &'a CpuProfile,
        genesis: &BlockEnvelopeV3,
        depths: Depths,
        replay: bool,
    ) -> Result<Self, String> {
        let pin = startup.payload();
        let opening = Self::opening(startup, profile, genesis, depths)?;
        let store = path.join(STORE);
        if !store.is_dir() {
            return Err("GD-08 journal is missing".into());
        }
        let db = Arc::new(DB::open(&Options::default(), store).map_err(message)?);
        let stored = checkpoint::read_manifest(&db, pin)?;
        let mut others = checkpoint::expected_keys(stored.as_ref().map(|(manifest, _)| manifest));
        let ids = stored
            .as_ref()
            .map_or(0, |(manifest, _)| manifest.generation);
        let mut state = match &stored {
            Some(stored) if !replay => {
                State::from_checkpoint(&db, startup, profile, genesis, depths, stored.clone())?
            }
            _ => opening,
        };
        let from = body_key(state.generation + 1);
        for row in db.iterator(IteratorMode::From(
            from.as_bytes(),
            rocksdb::Direction::Forward,
        )) {
            let (key, value) = row.map_err(message)?;
            // Bodies sort by generation and before everything else.
            let generation = state.generation + 1;
            if !key.starts_with(b"body/") {
                break;
            }
            if key.as_ref() != body_key(generation).as_bytes() {
                return Err("unexpected GD-08 journal row".into());
            }
            let block = decode_body(&value)?;
            let receipt = state.chain.accept(&block).map_err(message)?;
            state.generation = generation;
            state.record(receipt.block);
            if let Some(stored) = stored.as_ref().filter(|(m, _)| m.generation == generation) {
                state.verify_checkpoint(&db, pin, stored)?;
            }
        }
        // Nothing else may be there: a gap or a foreign key fails here.
        let (mut bodies, mut id_rows) = (0, 0);
        let mut rows = db.raw_iterator();
        rows.seek_to_first();
        while let Some(key) = rows.key() {
            // A replay compares all of them. Otherwise each is checked when it is read.
            if stored.is_some() && key.starts_with(checkpoint::ROWS) {
                rows.seek(checkpoint::ROWS_END);
                continue;
            }
            if key == body_key(bodies + 1).as_bytes() {
                bodies += 1;
            } else if key == checkpoint::id_key(id_rows + 1).as_bytes() {
                id_rows += 1;
            } else if key != HEAD_KEY && !others.remove(key) {
                return Err("unexpected GD-08 journal row".into());
            }
            rows.next();
        }
        rows.status().map_err(message)?;
        drop(rows);
        if bodies != state.generation || id_rows != ids || !others.is_empty() {
            return Err("missing GD-08 journal row".into());
        }
        let ledger = state.chain.ledger().map_err(message)?;
        ledger.audit().map_err(message)?;
        state.head = state.encode_head(pin)?;
        if db.get(HEAD_KEY).map_err(message)?.as_ref() != Some(&state.head) {
            return Err("GD-08 journal head differs from replay".into());
        }
        Ok(Self {
            db,
            pin: pin.to_vec(),
            binding: startup.binding(),
            state: Mutex::new(Some(state)),
        })
    }

    fn opening(
        startup: &'a AuthenticatedD8Startup<'_>,
        profile: &'a CpuProfile,
        genesis: &BlockEnvelopeV3,
        depths: Depths,
    ) -> Result<State<'a>, String> {
        if !startup.counts_blue_blocks() {
            return Err("GD-08 requires the work rules that count blue blocks".into());
        }
        let chain = Gd08ChainV3::new_with_depths(startup.binding(), profile, genesis, depths)
            .map_err(message)?;
        let mut state = State {
            chain,
            generation: 0,
            order: Vec::new(),
            known: BTreeMap::new(),
            genesis: genesis.clone(),
            checkpoint: None,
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
            .map_err(refused)
    }

    /// Build unsolved work on exactly the state named by `base`.
    pub fn draft(
        &self,
        base: &Gd08BaseV3,
        parents: Vec<BlockId>,
        timestamp_ns: u64,
        transactions: Vec<Transaction>,
    ) -> Result<BlockEnvelopeV3, Gd08JournalError> {
        self.build(base, |chain| {
            chain.draft(parents, timestamp_ns, transactions)
        })
    }

    /// As in `commit`: a refused draft changes nothing, but rows of this node that cannot
    /// be read close the writer.
    fn build(
        &self,
        base: &Gd08BaseV3,
        build: impl FnOnce(&mut Gd08ChainV3<'a>) -> Result<BlockEnvelopeV3, PulseError>,
    ) -> Result<BlockEnvelopeV3, Gd08JournalError> {
        let mut guard = self.lock()?;
        self.require_base(&guard, base)?;
        let mut state = guard.take().ok_or_else(unavailable)?;
        let built = build(&mut state.chain).map_err(refused);
        if !matches!(built, Err(Gd08JournalError::Unavailable(_))) {
            *guard = Some(state);
        }
        built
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
        self.build(base, |chain| {
            chain.compose(parents, timestamp_ns, claim, candidates)
        })
    }

    /// Read the published base and the selected tip's ledger under one writer lock.
    /// The callback must not reenter the journal.
    pub fn read_with_base<R>(
        &self,
        read: impl FnOnce(u64, &Gd08LedgerV3<'a>) -> R,
    ) -> Result<(Gd08BaseV3, R), Gd08JournalError> {
        let mut guard = self.lock()?;
        // Put back only once the ledger has reached the tip. If it cannot, a stored row was
        // not readable and nothing else may rely on this state.
        let mut state = guard.take().ok_or_else(unavailable)?;
        let base = state.base().map_err(Gd08JournalError::Unavailable)?;
        let ledger = state
            .chain
            .ledger()
            .map_err(|error| Gd08JournalError::Unavailable(message(error)))?;
        let value = read(base.generation, ledger);
        *guard = Some(state);
        Ok((base, value))
    }

    /// Read the monetary state of the selected tip with its generation, under the
    /// writer lock.
    pub fn read_ledger<R>(
        &self,
        read: impl FnOnce(u64, &Gd08LedgerV3<'a>) -> R,
    ) -> Result<R, Gd08JournalError> {
        self.read_with_base(read).map(|(_, value)| value)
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
        let state = published(&guard)?;
        ids.retain(|id| !state.is_accepted(id));
        Ok(ids)
    }

    pub fn body(&self, id: &str) -> Result<Option<BlockEnvelopeV3>, Gd08JournalError> {
        let guard = self.lock()?;
        let state = published(&guard)?;
        if let Some(block) = state.chain.body(id) {
            return Ok(Some(block.clone()));
        }
        if id == state.genesis.hash {
            return Ok(Some(state.genesis.clone()));
        }
        let Some(generation) = state.known.get(id) else {
            return Ok(None);
        };
        self.read_forgotten(id, *generation)
            .map(Some)
            .map_err(Gd08JournalError::Unavailable)
    }

    /// A body below the finality point. Only the disk has it, so check it again.
    fn read_forgotten(&self, id: &str, generation: u64) -> Result<BlockEnvelopeV3, String> {
        let bytes = self
            .db
            .get(body_key(generation))
            .map_err(message)?
            .ok_or("missing GD-08 journal body")?;
        let block = decode_body(&bytes)?;
        check_stored_body_v3(&block, self.binding).map_err(message)?;
        if block.hash != id {
            return Err("GD-08 journal body under another ID".into());
        }
        Ok(block)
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
        let current = published(&guard)?;
        let index = current.chain.index();
        let parents = &block.header.parents;
        if !parents.iter().all(|parent| current.is_accepted(parent)) {
            return Err(Gd08JournalError::MissingParent);
        }
        // A forgotten parent alone does not make the block avoid the finality point, but
        // whatever names one is as old or invalid. Neither can be told without history.
        if index.avoids_finality(parents) || !parents.iter().all(|p| index.contains(p)) {
            return Err(Gd08JournalError::BelowFinality);
        }
        // Taken before anything can fail: an early return or panic past this point
        // leaves the writer closed unless the state is explicitly put back.
        let mut state = guard.take().ok_or_else(unavailable)?;
        self.require_stored_head(&state)?;
        let accepted = encode_body(block)
            .map_err(Gd08JournalError::Rejected)
            .and_then(|body| {
                let receipt = state.chain.accept(block).map_err(refused)?;
                Ok((body, receipt))
            });
        let (body, receipt) = match accepted {
            Ok(accepted) => accepted,
            Err(error @ Gd08JournalError::Unavailable(_)) => return Err(error),
            Err(error) => {
                *guard = Some(state);
                return Err(error);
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
        state.record(receipt.block.clone());
        *guard = Some(state);
        Ok(receipt)
    }

    fn require_stored_head(&self, state: &State<'_>) -> Result<(), Gd08JournalError> {
        let stored = self
            .db
            .get(HEAD_KEY)
            .map_err(|error| Gd08JournalError::Unavailable(message(error)))?;
        if stored.as_ref() != Some(&state.head) {
            return Err(Gd08JournalError::Unavailable(
                "GD-08 journal head differs from the published state".into(),
            ));
        }
        Ok(())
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

/// A block or draft was refused, unless this node could not read its own rows.
fn refused(error: PulseError) -> Gd08JournalError {
    match error {
        PulseError::StorageError(_) => Gd08JournalError::Unavailable(message(error)),
        _ => Gd08JournalError::Rejected(message(error)),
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
#[path = "gd08_journal_v3/checkpoint_tests.rs"]
mod checkpoint_tests;
#[cfg(test)]
#[path = "gd08_journal_v3/tests.rs"]
mod tests;

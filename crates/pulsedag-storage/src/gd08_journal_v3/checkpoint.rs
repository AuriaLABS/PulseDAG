//! The node's own checkpoint inside its GD-08 journal.
//!
//! Provenance rows below the point move to disk for good: each checkpoint adds the new
//! ones and the node reads them from there. The checkpoint commits to all their changes,
//! but opening does not read them again. Each has a checksum that is checked when it is
//! used, and only the full replay notices one that is gone.
//!
//! Every accepted body stays on disk. A checkpoint only spares the node the replay of
//! the blocks below its finality point, and the memory for them. The head commits to the
//! manifest and the manifest to the checkpoint, and all are written in one synced batch.
//!
//! The protocol owner decided on 31 December 2026 that a node may rely on the checkpoint
//! that it wrote itself if the digests agree. That detects damage. It proves nothing to
//! anybody else: whoever can write to this directory can also write matching digests.
//! [`Gd08JournalV3::open_replayed`] still repeats the whole history from genesis, makes
//! the checkpoint again on the way and compares it.

use std::collections::BTreeSet;

use pulsedag_core::{
    gd08_chain_v3::{gd08_manifest_digest_v3, Gd08CheckpointV3, Gd08CutV3},
    spend_authorization_v3::ProvenanceStoreV3,
};
use serde::{Deserialize, Serialize};

use super::*;

const SCHEMA: &str = "pulsedag-native-v3-gd08-checkpoint-v2";
pub(super) const MANIFEST_KEY: &[u8] = b"checkpoint/manifest";
/// Provenance rows, under their own keys. Nothing sorts between the two.
pub(super) const ROWS: &[u8] = b"provenance/";
pub(super) const ROWS_END: &[u8] = b"provenance0";
const CHUNK: usize = 1 << 20;

fn row_key(key: &[u8]) -> Vec<u8> {
    [ROWS, key].concat()
}

struct Rows(Arc<DB>);

impl std::fmt::Debug for Rows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Rows")
    }
}

impl ProvenanceStoreV3 for Rows {
    fn row(&self, key: &[u8]) -> Result<Option<Vec<u8>>, String> {
        self.0.get(row_key(key)).map_err(message)
    }
}

/// Whether the stored provenance is exactly `rows`, which are sorted.
fn has_rows(db: &DB, rows: &[(Vec<u8>, Vec<u8>)]) -> Result<bool, String> {
    let mut rows = rows.iter();
    for row in db.iterator(IteratorMode::From(ROWS, rocksdb::Direction::Forward)) {
        let (key, value) = row.map_err(message)?;
        let Some(key) = key.strip_prefix(ROWS) else {
            break;
        };
        if rows.next().map(|(k, v)| (&k[..], &v[..])) != Some((key, &value[..])) {
            return Ok(false);
        }
    }
    Ok(rows.next().is_none())
}

fn chunk_key(generation: u64, part: usize) -> String {
    format!("checkpoint/{generation:016x}/{part:08x}")
}

pub(super) fn id_key(generation: u64) -> String {
    format!("id/{generation:016x}")
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    schema: String,
    startup_pin: String,
    /// Accepted blocks when it was made. The IDs of all of them are stored as rows.
    pub generation: u64,
    point: BlockId,
    digest: String,
    chunks: usize,
    /// Generations up to `generation` whose blocks do not lie below the point.
    later: Vec<u64>,
}

impl Manifest {
    fn encode(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(self).map_err(message)
    }
}

/// What the head commits to.
pub(super) fn commitment(manifest: &[u8]) -> String {
    hex::encode(gd08_manifest_digest_v3(manifest))
}

pub(super) fn read_manifest(db: &DB, pin: &[u8]) -> Result<Option<(Manifest, String)>, String> {
    let Some(bytes) = db.get(MANIFEST_KEY).map_err(message)? else {
        return Ok(None);
    };
    let manifest: Manifest = serde_json::from_slice(&bytes).map_err(message)?;
    if manifest.schema != SCHEMA
        || manifest.startup_pin != hex::encode(pin)
        || manifest.encode()? != bytes
    {
        return Err("GD-08 checkpoint of another history".into());
    }
    let commitment = commitment(&bytes);
    Ok(Some((manifest, commitment)))
}

fn read_checkpoint(db: &DB, manifest: &Manifest) -> Result<Gd08CheckpointV3, String> {
    let mut bytes = Vec::new();
    for part in 0..manifest.chunks {
        let chunk = db
            .get(chunk_key(manifest.generation, part))
            .map_err(message)?
            .ok_or("incomplete GD-08 checkpoint")?;
        bytes.extend_from_slice(&chunk);
    }
    let checkpoint: Gd08CheckpointV3 = serde_json::from_slice(&bytes).map_err(message)?;
    drop(bytes);
    if checkpoint.point() != manifest.point
        || hex::encode(checkpoint.digest().map_err(message)?) != manifest.digest
    {
        return Err("GD-08 checkpoint differs from its digest".into());
    }
    Ok(checkpoint)
}

/// The accepted IDs that the checkpoint covers, by generation.
fn read_ids(db: &DB, manifest: &Manifest) -> Result<Vec<BlockId>, String> {
    let mut ids = Vec::new();
    for row in db.iterator(IteratorMode::From(b"id/", rocksdb::Direction::Forward)) {
        let (key, value) = row.map_err(message)?;
        if !key.starts_with(b"id/") {
            break;
        }
        let generation = ids.len() as u64 + 1;
        if key.as_ref() != id_key(generation).as_bytes() {
            return Err("unexpected GD-08 journal row".into());
        }
        ids.push(String::from_utf8(value.to_vec()).map_err(message)?);
    }
    if ids.len() as u64 != manifest.generation {
        return Err("GD-08 checkpoint without all its IDs".into());
    }
    Ok(ids)
}

impl<'a> State<'a> {
    /// Continue from the stored checkpoint. Bodies below its point are not read.
    pub(super) fn from_checkpoint(
        db: &Arc<DB>,
        startup: &'a AuthenticatedD8Startup<'_>,
        profile: &'a CpuProfile,
        genesis: &BlockEnvelopeV3,
        depths: Depths,
        (manifest, commitment): (Manifest, String),
    ) -> Result<Self, String> {
        let checkpoint = read_checkpoint(db, &manifest)?;
        let order = read_ids(db, &manifest)?;
        let mut later = Vec::with_capacity(manifest.later.len());
        for &generation in &manifest.later {
            let bytes = db
                .get(body_key(generation))
                .map_err(message)?
                .ok_or("GD-08 checkpoint without all its bodies")?;
            let block = decode_body(&bytes)?;
            let known = usize::try_from(generation)
                .ok()
                .and_then(|at| order.get(at.checked_sub(1)?));
            if known != Some(&block.hash) {
                return Err("GD-08 journal body under another ID".into());
            }
            later.push(block);
        }
        let chain = Gd08ChainV3::resume_with_depths(
            startup.binding(),
            profile,
            checkpoint,
            Arc::new(Rows(db.clone())),
            later,
            depths,
        )
        .map_err(message)?;
        Ok(Self {
            chain,
            generation: manifest.generation,
            known: order.iter().cloned().zip(1..).collect(),
            order,
            genesis: genesis.clone(),
            checkpoint: Some((manifest, commitment)),
            head: Vec::new(),
        })
    }

    /// Make a checkpoint, unless the finality point has not moved. Once its rows are
    /// stored, `forget` drops what lies below its point.
    fn cut(&mut self, pin: &[u8]) -> Result<Option<(Manifest, Gd08CutV3, Vec<u8>)>, String> {
        let Some(cut) = self.chain.checkpoint().map_err(message)? else {
            return Ok(None);
        };
        let bytes = serde_json::to_vec(&cut.checkpoint).map_err(message)?;
        let later = (1..)
            .zip(&self.order)
            .filter(|(_, id)| cut.kept.contains(*id))
            .map(|(generation, _)| generation)
            .collect();
        let manifest = Manifest {
            schema: SCHEMA.into(),
            startup_pin: hex::encode(pin),
            generation: self.generation,
            point: cut.checkpoint.point().to_owned(),
            digest: hex::encode(cut.checkpoint.digest().map_err(message)?),
            chunks: bytes.len().div_ceil(CHUNK),
            later,
        };
        let commitment = commitment(&manifest.encode()?);
        self.checkpoint = Some((manifest.clone(), commitment));
        Ok(Some((manifest, cut, bytes)))
    }

    fn forget(&mut self, db: &Arc<DB>) -> Result<(), String> {
        let rows = Arc::new(Rows(db.clone()));
        self.chain.forget_below_finality(rows).map_err(message)
    }

    /// During a full replay: the checkpoint made here must be the stored one, and the
    /// provenance that this replay kept in memory must be on disk.
    pub(super) fn verify_checkpoint(
        &mut self,
        db: &Arc<DB>,
        pin: &[u8],
        stored: &(Manifest, String),
    ) -> Result<(), String> {
        let ids = read_ids(db, &stored.0)?;
        read_checkpoint(db, &stored.0)?;
        let made = self.cut(pin)?;
        let same = self
            .checkpoint
            .as_ref()
            .is_some_and(|(_, commitment)| *commitment == stored.1);
        let Some((_, cut, _)) = made.filter(|_| same && ids == self.order) else {
            return Err("GD-08 checkpoint differs from replay".into());
        };
        if !has_rows(db, &cut.rows)? {
            return Err("stored GD-08 provenance differs from replay".into());
        }
        self.forget(db)
    }
}

impl Gd08JournalV3<'_> {
    /// One finality depth, so that a restart checks at most two of them again.
    pub const CHECKPOINT_EVERY: u64 = FINALITY_DEPTH_V3;

    /// Write a new checkpoint once at least `every` blocks were accepted since the last
    /// one and the finality point has moved. Returns the generation it was made at.
    ///
    /// The writer lock is held meanwhile: nothing is accepted and nobody gets work.
    pub fn checkpoint(&self, every: u64) -> Result<Option<u64>, Gd08JournalError> {
        self.write_checkpoint(every, |db, batch| {
            let mut options = WriteOptions::default();
            options.set_sync(true);
            db.write_opt(batch, &options).map_err(message)
        })
    }

    pub(super) fn write_checkpoint(
        &self,
        every: u64,
        persist: impl FnOnce(&DB, WriteBatch) -> Result<(), String>,
    ) -> Result<Option<u64>, Gd08JournalError> {
        let mut guard = self.lock()?;
        let current = published(&guard)?;
        let last = current.checkpoint.as_ref().map(|(m, _)| m.clone());
        let since = last.as_ref().map_or(0, |manifest| manifest.generation);
        if current.generation - since < every.max(1) {
            return Ok(None);
        }
        // As in `commit`: a failure past this point leaves the writer closed.
        let mut state = guard.take().ok_or_else(unavailable)?;
        self.require_stored_head(&state)?;
        let made = state
            .cut(&self.pin)
            .map_err(Gd08JournalError::Unavailable)?;
        let Some((manifest, cut, bytes)) = made else {
            *guard = Some(state);
            return Ok(None);
        };
        state.head = state
            .encode_head(&self.pin)
            .map_err(Gd08JournalError::Unavailable)?;
        let mut batch = WriteBatch::default();
        if let Some(last) = &last {
            for part in 0..last.chunks {
                batch.delete(chunk_key(last.generation, part));
            }
        }
        for (part, chunk) in bytes.chunks(CHUNK).enumerate() {
            batch.put(chunk_key(manifest.generation, part), chunk);
        }
        for (generation, id) in (1..).zip(&state.order).skip(since as usize) {
            batch.put(id_key(generation), id);
        }
        for (key, row) in &cut.rows {
            batch.put(row_key(key), row);
        }
        let encoded = manifest.encode().map_err(Gd08JournalError::Unavailable)?;
        batch.put(MANIFEST_KEY, encoded);
        batch.put(HEAD_KEY, &state.head);
        persist(&self.db, batch).map_err(Gd08JournalError::Unavailable)?;
        drop(cut);
        state
            .forget(&self.db)
            .map_err(Gd08JournalError::Unavailable)?;
        *guard = Some(state);
        Ok(Some(manifest.generation))
    }
}

/// Every key that a journal with this manifest may have besides bodies, IDs and head.
pub(super) fn expected_keys(manifest: Option<&Manifest>) -> BTreeSet<Vec<u8>> {
    let mut keys = BTreeSet::new();
    if let Some(manifest) = manifest {
        keys.insert(MANIFEST_KEY.to_vec());
        keys.extend((0..manifest.chunks).map(|part| chunk_key(manifest.generation, part).into()));
    }
    keys
}

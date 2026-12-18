//! A separate two-block journal over the verified offline fork. The caller
//! must rederive the opening from genesis and separately pin the recovery tip.
//! Never opened on an accepted-state database.

use std::{collections::BTreeMap, fs, path::Path, sync::Mutex};

use pulsedag_core::{
    block_envelope_v3::BlockEnvelopeV3,
    native_gd08_hybrid_ordinary_trial_v3::pulsehash::maturity::{Boundary, FirstMaturity},
};
use rocksdb::{IteratorMode, Options, WriteBatch, WriteOptions, DB};
use serde_json::json;

const STORE: &str = "pulsehash-d8-maturity-study-v1.rocksdb";
const OPENING: u64 = 7_200;
const MAX_BODY_BYTES: usize = 64 * 1024;
type Rows = BTreeMap<String, Vec<u8>>;

fn message(error: impl std::fmt::Display) -> String {
    error.to_string()
}

// One complete live view includes both the regular and coinbase outputs.
// No independent in-memory counter is used to calculate supply.
fn record(view: &FirstMaturity<'_>) -> Result<Vec<u8>, String> {
    let edge = view.boundary();
    let coins: Vec<_> = view.coins().values().collect();
    serde_json::to_vec(&json!({
        "schema": "pulsehash-d8-maturity-study-v1",
        "generation": edge.score - OPENING + 1,
        "score": edge.score, "tip": edge.tip, "height": edge.height,
        "root": edge.root, "balance": edge.balance, "issued": edge.issued,
        "fees": edge.fees, "reserved": edge.reserved, "coins": coins
    }))
    .map_err(message)
}

struct State<'a> {
    view: FirstMaturity<'a>,
    rows: Rows,
}

impl<'a> State<'a> {
    fn new(view: FirstMaturity<'a>) -> Result<Self, String> {
        if view.boundary().score != OPENING || !view.coins().is_empty() {
            return Err("expected the verified view immediately before maturity".into());
        }
        let bytes = record(&view)?;
        let rows = Rows::from([
            ("head".into(), bytes.clone()),
            (format!("journal/{OPENING}"), bytes),
        ]);
        Ok(Self { view, rows })
    }

    fn extend(&mut self, block: &BlockEnvelopeV3, body: Vec<u8>) -> Result<(), String> {
        self.view.append(block).map_err(message)?;
        let bytes = record(&self.view)?;
        let edge = self.view.boundary();
        self.rows.insert(format!("body/{}", edge.tip), body);
        self.rows.insert(format!("member/{}", edge.tip), vec![1]);
        self.rows
            .insert(format!("journal/{}", edge.score), bytes.clone());
        self.rows.insert("head".into(), bytes);
        Ok(())
    }

    fn persist(&self, db: &DB) -> Result<(), String> {
        let mut batch = WriteBatch::default();
        for (key, value) in &self.rows {
            batch.put(key.as_bytes(), value);
        }
        let mut options = WriteOptions::default();
        options.set_sync(true);
        db.write_opt(batch, &options).map_err(message)
    }

    fn audit(&self, db: &DB) -> Result<(), String> {
        let mut iter = db.iterator(IteratorMode::Start);
        for (key, value) in &self.rows {
            let item = iter.next().ok_or("incomplete maturity journal")?;
            let (k, v) = item.map_err(message)?;
            if k.as_ref() != key.as_bytes() || v.as_ref() != value.as_slice() {
                return Err("maturity journal differs from replay".into());
            }
        }
        if iter.next().is_some() {
            return Err("unexpected maturity journal data".into());
        }
        Ok(())
    }
}

/// A single owner serializes validation, synchronous persistence and
/// publication. Any ambiguous write or panic requires a fresh audited open.
pub struct PulseHashMaturityJournal<'a> {
    db: DB,
    state: Mutex<Option<State<'a>>>,
}

impl<'a> PulseHashMaturityJournal<'a> {
    /// Start in a new directory only. Never initialize over an existing store.
    pub fn create(path: &Path, opening: FirstMaturity<'a>) -> Result<Self, String> {
        let state = State::new(opening)?;
        fs::create_dir(path).map_err(message)?;
        let mut options = Options::default();
        options.create_if_missing(true);
        options.set_error_if_exists(true);
        let db = DB::open(&options, path.join(STORE)).map_err(message)?;
        state.persist(&db)?;
        Ok(Self {
            db,
            state: Mutex::new(Some(state)),
        })
    }

    /// Supply the independently expected suffix, in order, and a fresh
    /// genesis replay through 7,200. Database rows cannot authorize a tip.
    pub fn recover(
        path: &Path,
        opening: FirstMaturity<'a>,
        suffix: &[BlockEnvelopeV3],
    ) -> Result<Self, String> {
        if suffix.len() > 2 {
            return Err("maturity suffix exceeds the study limit".into());
        }
        let mut state = State::new(opening)?;
        for block in suffix {
            state.extend(block, encode(block)?)?;
        }
        let db = DB::open(&Options::default(), path.join(STORE)).map_err(message)?;
        state.audit(&db)?;
        Ok(Self {
            db,
            state: Mutex::new(Some(state)),
        })
    }

    /// Return the last fully published view for a new proposal.
    pub fn boundary(&self) -> Result<Boundary, String> {
        let published = self.state.lock().map_err(|_| "poisoned maturity writer")?;
        let current = published.as_ref().ok_or("maturity writer requires audit")?;
        Ok(current.view.boundary().clone())
    }

    /// The caller can propose a child and identify its base. Only the
    /// evaluator computes the closing state. No rows enter through this API.
    pub fn submit(&self, base: &Boundary, block: &BlockEnvelopeV3) -> Result<Boundary, String> {
        let mut published = self.state.lock().map_err(|_| "poisoned maturity writer")?;
        let current = published.as_ref().ok_or("maturity writer requires audit")?;
        if current.view.boundary() != base {
            return Err("stale maturity proposal".into());
        }
        let body = encode(block)?;
        let mut state = published.take().ok_or("maturity writer requires audit")?;
        state.audit(&self.db)?;
        if let Err(error) = state.extend(block, body) {
            // The evaluator leaves the view untouched on validation failure.
            // A later serialization failure is uncertain and stays disabled.
            if state.view.boundary() == base {
                *published = Some(state);
            }
            return Err(error);
        }
        #[cfg(test)]
        tests::stop_if_armed(tests::BEFORE_BATCH);
        state.persist(&self.db)?;
        #[cfg(test)]
        tests::stop_if_armed(tests::AFTER_SYNC);
        let receipt = state.view.boundary().clone();
        *published = Some(state);
        Ok(receipt)
    }
}

fn encode(block: &BlockEnvelopeV3) -> Result<Vec<u8>, String> {
    let mut bytes = vec![0; MAX_BODY_BYTES];
    let mut target = std::io::Cursor::new(bytes.as_mut_slice());
    serde_json::to_writer(&mut target, block).map_err(message)?;
    let len = target.position() as usize;
    bytes.truncate(len);
    Ok(bytes)
}

#[cfg(test)]
mod tests;

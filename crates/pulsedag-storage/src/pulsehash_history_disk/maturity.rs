//! A separate two-position journal over the verified offline fork. The caller
//! must rederive the opening from genesis and pin the full sequence of commits.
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
fn record(view: &FirstMaturity<'_>, generation: u64) -> Result<Vec<u8>, String> {
    let edge = view.boundary();
    let coins: Vec<_> = view.coins().values().collect();
    serde_json::to_vec(&json!({
        "schema": "pulsehash-d8-maturity-study-v1",
        "generation": generation,
        "score": edge.score, "tip": edge.tip, "height": edge.height,
        "root": edge.root, "balance": edge.balance, "issued": edge.issued,
        "fees": edge.fees, "reserved": edge.reserved, "coins": coins
    }))
    .map_err(message)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Extend,
    ReplaceTerminal,
}

struct State<'a> {
    view: FirstMaturity<'a>,
    opening: Option<FirstMaturity<'a>>,
    release: Option<FirstMaturity<'a>>,
    generation: u64,
    rows: Rows,
}

impl<'a> State<'a> {
    fn new(view: FirstMaturity<'a>) -> Result<Self, String> {
        if view.boundary().score != OPENING || !view.coins().is_empty() {
            return Err("expected the verified view immediately before maturity".into());
        }
        let bytes = record(&view, 1)?;
        let rows = Rows::from([
            ("head".into(), bytes.clone()),
            (format!("journal/{OPENING}"), bytes),
        ]);
        Ok(Self {
            view,
            opening: None,
            release: None,
            generation: 1,
            rows,
        })
    }

    fn advance(
        &mut self,
        step: Step,
        block: &BlockEnvelopeV3,
        body: Vec<u8>,
    ) -> Result<(), String> {
        let parent = match step {
            Step::Extend => &self.view,
            Step::ReplaceTerminal => self
                .release
                .as_ref()
                .ok_or("no replaceable terminal child")?,
        };
        // Both children must independently pass the same parent's D=8 target,
        // height, blue score and monetary checks. Only the ID can break this tie.
        let mut next = parent.clone();
        next.append(block).map_err(message)?;
        let prior = self.view.boundary();
        let edge = next.boundary();
        if step == Step::ReplaceTerminal && edge.tip >= prior.tip {
            return Err("terminal sibling does not win the tie".into());
        }
        let generation = self
            .generation
            .checked_add(1)
            .ok_or("generation overflow")?;
        let bytes = record(&next, generation)?;
        if step == Step::ReplaceTerminal {
            self.rows.remove(&format!("body/{}", prior.tip));
            self.rows.remove(&format!("member/{}", prior.tip));
            self.rows
                .insert("displaced".into(), prior.tip.as_bytes().to_vec());
        }
        self.rows.insert(format!("body/{}", edge.tip), body);
        self.rows.insert(format!("member/{}", edge.tip), vec![1]);
        self.rows
            .insert(format!("journal/{}", edge.score), bytes.clone());
        self.rows.insert("head".into(), bytes);
        // Both rollback points are private views from this writer. Consume
        // both on either kind of switch so no old proposal can become fresh.
        let previous = std::mem::replace(&mut self.view, next);
        if step == Step::ReplaceTerminal {
            self.opening = None;
            self.release = None;
        } else if previous.boundary().score == OPENING {
            self.opening = Some(previous);
        } else {
            self.release = Some(previous);
        }
        self.generation = generation;
        Ok(())
    }

    fn replace_pair(
        &mut self,
        first: &BlockEnvelopeV3,
        second: &BlockEnvelopeV3,
    ) -> Result<(), String> {
        let old_first = self
            .release
            .as_ref()
            .ok_or("no replaceable pair")?
            .boundary();
        let old_second = self.view.boundary();
        if first.hash == old_first.tip {
            return Err("use terminal replacement for a shared release".into());
        }

        // Re-evaluate the release and spend from the common parent. Never
        // derive the new child target or spendable set from the losing tip.
        let bodies = [encode(first)?, encode(second)?];
        let mut release = self.opening.as_ref().ok_or("missing opening")?.clone();
        release.append(first).map_err(message)?;
        let mut next = release.clone();
        next.append(second).map_err(message)?;
        if !next.wins_maturity_pair(&self.view).map_err(message)? {
            return Err("replacement pair does not win".into());
        }

        let generation = self
            .generation
            .checked_add(1)
            .ok_or("generation overflow")?;
        let records = [record(&release, generation)?, record(&next, generation)?];
        // No fallible preparation remains. Both positions belong to the same
        // synchronous batch and share a single publication generation.
        for (key, old) in [("displaced_release", old_first), ("displaced", old_second)] {
            self.rows.remove(&format!("body/{}", old.tip));
            self.rows.remove(&format!("member/{}", old.tip));
            self.rows.insert(key.into(), old.tip.as_bytes().to_vec());
        }
        self.rows.insert("head".into(), records[1].clone());
        for ((view, body), bytes) in [release.boundary(), next.boundary()]
            .into_iter()
            .zip(bodies)
            .zip(records)
        {
            self.rows.insert(format!("body/{}", view.tip), body);
            self.rows.insert(format!("member/{}", view.tip), vec![1]);
            self.rows.insert(format!("journal/{}", view.score), bytes);
        }
        self.view = next;
        self.generation = generation;
        self.opening = None;
        self.release = None;
        Ok(())
    }

    fn persist(&self, db: &DB) -> Result<(), String> {
        let mut batch = WriteBatch::default();
        for displaced in ["displaced_release", "displaced"]
            .iter()
            .filter_map(|key| self.rows.get(*key))
        {
            for prefix in [b"body/".as_slice(), b"member/"] {
                batch.delete([prefix, displaced.as_slice()].concat());
            }
        }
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

    /// Supply a fresh replay through 7,200 and the independent commit order.
    /// After both initial blocks, supply either one winning sibling or the
    /// entire replacement pair. A winning chain alone fails the byte audit.
    pub fn recover(
        path: &Path,
        opening: FirstMaturity<'a>,
        suffix: &[BlockEnvelopeV3],
    ) -> Result<Self, String> {
        if suffix.len() > 4 {
            return Err("maturity suffix exceeds the study limit".into());
        }
        let mut state = State::new(opening)?;
        let (initial, replacement) = suffix.split_at(suffix.len().min(2));
        for block in initial {
            state.advance(Step::Extend, block, encode(block)?)?;
        }
        match replacement {
            [] => {}
            [sibling] => state.advance(Step::ReplaceTerminal, sibling, encode(sibling)?)?,
            [first, second] => state.replace_pair(first, second)?,
            _ => unreachable!("suffix size checked above"),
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
        self.commit(base, |state| {
            state.advance(Step::Extend, block, encode(block)?)
        })
    }

    /// Replace the first child of the 7,201 release once, under the offline
    /// equal-work tie rule. An ordinary submission never triggers rollback.
    pub fn replace_terminal(
        &self,
        base: &Boundary,
        sibling: &BlockEnvelopeV3,
    ) -> Result<Boundary, String> {
        self.commit(base, |state| {
            state.advance(Step::ReplaceTerminal, sibling, encode(sibling)?)
        })
    }

    /// Switch both positions in one generation, starting at the retained
    /// 7,200 opening. Competing callers must name the current 7,202 tip.
    pub fn replace_pair(
        &self,
        base: &Boundary,
        first: &BlockEnvelopeV3,
        second: &BlockEnvelopeV3,
    ) -> Result<Boundary, String> {
        self.commit(base, |state| state.replace_pair(first, second))
    }

    fn commit(
        &self,
        base: &Boundary,
        prepare: impl FnOnce(&mut State<'a>) -> Result<(), String>,
    ) -> Result<Boundary, String> {
        let mut published = self.state.lock().map_err(|_| "poisoned maturity writer")?;
        let current = published.as_ref().ok_or("maturity writer requires audit")?;
        if current.view.boundary() != base {
            return Err("stale maturity proposal".into());
        }
        let mut state = published.take().ok_or("maturity writer requires audit")?;
        state.audit(&self.db)?;
        if let Err(error) = prepare(&mut state) {
            // All fallible preparation precedes mutation of the writer state.
            *published = Some(state);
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

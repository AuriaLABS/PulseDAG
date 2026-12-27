//! A separate two-position journal over the verified offline fork. The caller
//! must rederive the opening from genesis and pin the full sequence of commits.
//! Never opened on an accepted-state database.

use std::{collections::BTreeMap, fs, path::Path, sync::Mutex};

use pulsedag_core::{
    block_envelope_v3::BlockEnvelopeV3,
    header_v3::compute_block_hash_v3,
    native_gd08_hybrid_ordinary_trial_v3::pulsehash::maturity::{
        Boundary, FirstMaturity, ReplayCommitments,
    },
    pulsehash_startup_study::AuthenticatedD8Startup,
    types::Transaction,
};
use rocksdb::{IteratorMode, Options, WriteBatch, WriteOptions, DB};
use serde_json::json;

const STORE: &str = "pulsehash-d8-maturity-study-v2.rocksdb";
const SEALED_STORE: &str = "pulsehash-d8-maturity-authenticated-study-v1.rocksdb";
const OPENING: u64 = 7_200;
const STARTUP_PIN_KEY: &str = "startup/pin";
const MAX_BODY_BYTES: usize = 64 * 1024;
type Rows = BTreeMap<String, Vec<u8>>;

fn message(error: impl std::fmt::Display) -> String {
    error.to_string()
}

// One complete live view includes both the regular and coinbase outputs.
// No independent in-memory counter is used to calculate supply.
fn record(
    view: &FirstMaturity<'_>,
    generation: u64,
    startup_pin: Option<&[u8]>,
) -> Result<Vec<u8>, String> {
    let edge = view.boundary();
    let coins: Vec<_> = view.coins().values().collect();
    let mut value = json!({
        "schema": "pulsehash-d8-maturity-study-v2",
        "commitments": view.commitments(generation),
        "generation": generation,
        "score": edge.score, "tip": edge.tip, "height": edge.height,
        "root": edge.root, "balance": edge.balance, "issued": edge.issued,
        "fees": edge.fees, "reserved": edge.reserved, "coins": coins
    });
    if let Some(pin) = startup_pin {
        // Seal every committed view, not just a removable metadata key.
        value["schema"] = json!("pulsehash-d8-maturity-authenticated-study-v1");
        value["startup_pin"] = json!(hex::encode(pin));
    }
    serde_json::to_vec(&value).map_err(message)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Extend,
    ReplaceTerminal,
}

#[derive(Clone)]
struct State<'a> {
    view: FirstMaturity<'a>,
    opening: Option<FirstMaturity<'a>>,
    release: Option<FirstMaturity<'a>>,
    generation: u64,
    rows: Rows,
}

impl<'a> State<'a> {
    fn new(view: FirstMaturity<'a>) -> Result<Self, String> {
        Self::new_with_pin(view, None)
    }

    fn new_with_pin(view: FirstMaturity<'a>, pin: Option<&[u8]>) -> Result<Self, String> {
        if view.boundary().score != OPENING || !view.coins().is_empty() {
            return Err("expected the verified view immediately before maturity".into());
        }
        let bytes = record(&view, 1, pin)?;
        let mut rows = Rows::from([
            ("head".into(), bytes.clone()),
            (format!("journal/{OPENING}"), bytes),
        ]);
        if let Some(pin) = pin {
            rows.insert(STARTUP_PIN_KEY.into(), pin.to_vec());
        }
        Ok(Self {
            view,
            opening: None,
            release: None,
            generation: 1,
            rows,
        })
    }

    fn new_authenticated(
        view: FirstMaturity<'a>,
        startup: &AuthenticatedD8Startup<'_>,
    ) -> Result<Self, String> {
        let state = Self::new_with_pin(view, Some(startup.payload()))?;
        // Authenticate before creating or opening a durable database.
        state.base().require_sealed_startup(startup)?;
        Ok(state)
    }

    fn base(&self) -> PulseHashMaturityBase {
        PulseHashMaturityBase {
            boundary: self.view.boundary().clone(),
            commitments: self.view.commitments(self.generation),
            startup_pin: self.rows.get(STARTUP_PIN_KEY).cloned(),
        }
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
        let bytes = record(
            &next,
            generation,
            self.rows.get(STARTUP_PIN_KEY).map(Vec::as_slice),
        )?;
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
        let pin = self.rows.get(STARTUP_PIN_KEY).map(Vec::as_slice);
        let records = [
            record(&release, generation, pin)?,
            record(&next, generation, pin)?,
        ];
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

/// Opaque snapshot token for the isolated D=8 monetary study. A monetary
/// boundary alone is not an admission base: the generation, identity and
/// authenticated history/order must also match, even if the tip is unchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PulseHashMaturityBase {
    boundary: Boundary,
    commitments: ReplayCommitments,
    // None is reserved for the historical isolated study. A sealed base must
    // also compare the exact authenticated startup configuration.
    startup_pin: Option<Vec<u8>>,
}

impl PulseHashMaturityBase {
    pub fn boundary(&self) -> &Boundary {
        &self.boundary
    }

    pub fn commitments(&self) -> &ReplayCommitments {
        &self.commitments
    }

    fn require_startup(&self, startup: &AuthenticatedD8Startup<'_>) -> Result<(), String> {
        let binding = startup.binding();
        if self.commitments.chain != binding.chain_id()
            || self.commitments.genesis != hex::encode(binding.genesis_hash())
            || !self.commitments.eligible_only
        {
            return Err("maturity startup identity differs from audited replay".to_owned());
        }
        if let Some(pin) = &self.startup_pin {
            if pin.as_slice() != startup.payload() {
                return Err("maturity startup pin differs from durable configuration".into());
            }
        }
        Ok(())
    }

    fn require_sealed_startup(&self, startup: &AuthenticatedD8Startup<'_>) -> Result<(), String> {
        if self.startup_pin.is_none() {
            return Err("missing authenticated maturity startup pin".into());
        }
        self.require_startup(startup)
    }
}

// Private, non-serializable capability. Only the journal's evaluator paths
// construct it. Never deserialize a transition from RPC or the database.
struct ValidatedTransition<'a> {
    base: PulseHashMaturityBase,
    next: State<'a>,
}

impl<'a> ValidatedTransition<'a> {
    fn evaluate<E: From<String>>(
        current: &State<'a>,
        base: PulseHashMaturityBase,
        prepare: impl FnOnce(&mut State<'a>) -> Result<(), E>,
    ) -> Result<Self, E> {
        let expected = current
            .generation
            .checked_add(1)
            .ok_or_else(|| "generation overflow".to_owned())?;
        // Never mutate the published state during preparation, even on a
        // rejected proposal. This bounded study clones the verified view.
        let mut next = current.clone();
        prepare(&mut next)?;
        if next.generation != expected {
            return Err("invalid transition generation".to_owned().into());
        }
        Ok(Self { base, next })
    }
}

/// Retained by the issuer. A worker may supply only a job ID and nonce.
/// The solved block hash is never part of a job.
pub struct PulseHashMaturityJob {
    id: String,
    draft: BlockEnvelopeV3,
    base: PulseHashMaturityBase,
}

/// Separate a stale worker and invalid proof from failures requiring audit.
#[derive(Debug, PartialEq, Eq)]
pub enum PulseHashNonceError {
    Stale,
    Invalid,
    Unavailable(String),
}

impl From<String> for PulseHashNonceError {
    fn from(error: String) -> Self {
        Self::Unavailable(error)
    }
}

impl PulseHashMaturityJob {
    fn checked(state: &State<'_>, draft: &BlockEnvelopeV3) -> Result<Self, String> {
        // The empty hash becomes 64 ASCII hex digits. A one-digit
        // nonce may grow to the 20 decimal digits of u64::MAX.
        if encode(draft)?.len() > MAX_BODY_BYTES - 64 - 19 {
            return Err("insufficient space for solved maturity block".into());
        }
        let id = state
            .view
            .prepare_job_id(state.generation, draft)
            .map_err(message)?;
        Ok(Self {
            id,
            draft: draft.clone(),
            base: state.base(),
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn draft(&self) -> &BlockEnvelopeV3 {
        &self.draft
    }

    pub fn base(&self) -> &Boundary {
        self.base.boundary()
    }

    pub fn accepted_base(&self) -> &PulseHashMaturityBase {
        &self.base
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
        Self::create_from_state(path, STORE, State::new(opening)?)
    }

    fn create_from_state(path: &Path, store: &str, state: State<'a>) -> Result<Self, String> {
        fs::create_dir(path).map_err(message)?;
        let mut options = Options::default();
        options.create_if_missing(true);
        options.set_error_if_exists(true);
        let db = DB::open(&options, path.join(store)).map_err(message)?;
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
        Self::recover_from_state(path, STORE, State::new(opening)?, suffix)
    }

    fn recover_from_state(
        path: &Path,
        store: &str,
        mut state: State<'a>,
        suffix: &[BlockEnvelopeV3],
    ) -> Result<Self, String> {
        if suffix.len() > 4 {
            return Err("maturity suffix exceeds the study limit".into());
        }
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
        let database_path = path.join(store);
        if !database_path.is_dir() {
            return Err("maturity journal namespace missing".into());
        }
        let db = DB::open(&Options::default(), database_path).map_err(message)?;
        state.audit(&db)?;
        Ok(Self {
            db,
            state: Mutex::new(Some(state)),
        })
    }

    /// A cached job must never be offered after a failed disk audit.
    pub fn boundary(&self) -> Result<Boundary, String> {
        self.with_audit(|state| Ok(state.view.boundary().clone()))
    }

    /// Pin the full base of a proposed transition in one audited read.
    pub fn accepted_base(&self) -> Result<PulseHashMaturityBase, String> {
        self.with_audit(|state| Ok(state.base()))
    }

    /// Check the local D8 identity against the independently audited base.
    pub fn authenticated_accepted_base(
        &self,
        startup: &AuthenticatedD8Startup<'_>,
    ) -> Result<PulseHashMaturityBase, String> {
        self.with_audit(|state| {
            let base = state.base();
            base.require_startup(startup)?;
            Ok(base)
        })
    }

    /// Return the generation, history and order as one audited view.
    pub fn commitments(&self) -> Result<ReplayCommitments, String> {
        self.with_audit(|state| Ok(state.view.commitments(state.generation)))
    }

    fn with_audit<T>(
        &self,
        read: impl FnOnce(&State<'a>) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut published = self.state.lock().map_err(|_| "poisoned maturity writer")?;
        let state = published.as_ref().ok_or("maturity writer requires audit")?;
        if let Err(error) = state.audit(&self.db) {
            *published = None;
            return Err(error);
        }
        read(state)
    }

    /// Validate the complete nonce-zero body before offering work. Retain a
    /// private copy so a submission cannot substitute any transaction or root.
    pub fn prepare_job(&self, draft: &BlockEnvelopeV3) -> Result<PulseHashMaturityJob, String> {
        self.with_audit(|state| PulseHashMaturityJob::checked(state, draft))
    }

    /// A local issuer supplies the timestamp and transactions only. Derive
    /// and preflight the complete work item under one audited writer lock.
    pub fn build_job(
        &self,
        timestamp_ns: u64,
        transactions: Vec<Transaction>,
    ) -> Result<PulseHashMaturityJob, String> {
        self.with_audit(|state| Self::build_job_at(state, timestamp_ns, transactions))
    }

    /// Authenticated variant for the local issuer. The exact replay identity
    /// and eligible-only policy must match before deriving any work.
    pub fn build_authenticated_job(
        &self,
        startup: &AuthenticatedD8Startup<'_>,
        timestamp_ns: u64,
        transactions: Vec<Transaction>,
    ) -> Result<PulseHashMaturityJob, String> {
        self.with_audit(|state| {
            state.base().require_startup(startup)?;
            Self::build_job_at(state, timestamp_ns, transactions)
        })
    }

    fn build_job_at(
        state: &State<'a>,
        timestamp_ns: u64,
        transactions: Vec<Transaction>,
    ) -> Result<PulseHashMaturityJob, String> {
        let draft = state
            .view
            .build_draft(timestamp_ns, transactions)
            .map_err(message)?;
        PulseHashMaturityJob::checked(state, &draft)
    }

    /// The same lock covers audit, the independent job check, monetary
    /// evaluation, sync and publication. Never refresh a stale job in place.
    pub fn submit_nonce(
        &self,
        job: &PulseHashMaturityJob,
        submitted_id: &str,
        nonce: u64,
    ) -> Result<Boundary, PulseHashNonceError> {
        self.publish(&job.base, PulseHashNonceError::Stale, |state| {
            Self::apply_nonce(state, job, submitted_id, nonce)
        })
    }

    /// Recheck the local authenticated D8 identity under the exclusive
    /// writer lock, before evaluating or persisting the retained job.
    pub fn submit_authenticated_nonce(
        &self,
        startup: &AuthenticatedD8Startup<'_>,
        job: &PulseHashMaturityJob,
        submitted_id: &str,
        nonce: u64,
    ) -> Result<Boundary, PulseHashNonceError> {
        self.publish(&job.base, PulseHashNonceError::Stale, |state| {
            state.base().require_startup(startup)?;
            Self::apply_nonce(state, job, submitted_id, nonce)
        })
    }

    fn apply_nonce(
        state: &mut State<'a>,
        job: &PulseHashMaturityJob,
        submitted_id: &str,
        nonce: u64,
    ) -> Result<(), PulseHashNonceError> {
        if submitted_id != job.id
            || state
                .view
                .prepare_job_id(state.generation, &job.draft)
                .map_err(message)?
                != job.id
        {
            return Err(PulseHashNonceError::Stale);
        }
        let mut block = job.draft.clone();
        block.header.nonce = nonce;
        block.hash = compute_block_hash_v3(&block.header, &block.chain_id).map_err(message)?;
        state
            .advance(Step::Extend, &block, encode(&block)?)
            .map_err(|_| PulseHashNonceError::Invalid)
    }

    /// The caller can propose a child and identify its base. Only the
    /// evaluator computes the closing state. No rows enter through this API.
    pub fn submit(
        &self,
        base: &PulseHashMaturityBase,
        block: &BlockEnvelopeV3,
    ) -> Result<Boundary, String> {
        self.commit(base, |state| {
            state.advance(Step::Extend, block, encode(block)?)
        })
    }

    /// Replace the first child of the 7,201 release once, under the offline
    /// equal-work tie rule. An ordinary submission never triggers rollback.
    pub fn replace_terminal(
        &self,
        base: &PulseHashMaturityBase,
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
        base: &PulseHashMaturityBase,
        first: &BlockEnvelopeV3,
        second: &BlockEnvelopeV3,
    ) -> Result<Boundary, String> {
        self.commit(base, |state| state.replace_pair(first, second))
    }

    fn commit(
        &self,
        base: &PulseHashMaturityBase,
        prepare: impl FnOnce(&mut State<'a>) -> Result<(), String>,
    ) -> Result<Boundary, String> {
        self.publish(base, "stale maturity proposal".to_owned(), prepare)
    }

    fn publish<E: From<String>>(
        &self,
        base: &PulseHashMaturityBase,
        stale: E,
        prepare: impl FnOnce(&mut State<'a>) -> Result<(), E>,
    ) -> Result<Boundary, E> {
        self.publish_with(base, stale, prepare, |state, db| state.persist(db))
    }

    fn publish_with<E: From<String>>(
        &self,
        base: &PulseHashMaturityBase,
        stale: E,
        prepare: impl FnOnce(&mut State<'a>) -> Result<(), E>,
        persist: impl FnOnce(&State<'a>, &DB) -> Result<(), String>,
    ) -> Result<Boundary, E> {
        let mut published = self
            .state
            .lock()
            .map_err(|_| "poisoned maturity writer".to_owned())?;
        // Take the state before audit. A storage error or panic must leave
        // this handle unavailable, not expose a potentially stale view.
        let current = published
            .take()
            .ok_or_else(|| "maturity writer requires audit".to_owned())?;
        current.audit(&self.db)?;
        let current_base = current.base();
        if &current_base != base {
            *published = Some(current);
            return Err(stale);
        }
        let transition = match ValidatedTransition::evaluate(&current, current_base, prepare) {
            Ok(transition) => transition,
            Err(error) => {
                *published = Some(current);
                return Err(error);
            }
        };
        // The same exclusive writer lock covers validation, base comparison,
        // sync and publication. Never relabel a stale transition.
        if &transition.base != base {
            *published = Some(current);
            return Err(stale);
        }
        #[cfg(test)]
        tests::stop_if_armed(tests::BEFORE_BATCH);
        persist(&transition.next, &self.db)?;
        #[cfg(test)]
        tests::stop_if_armed(tests::AFTER_SYNC);
        let receipt = transition.next.view.boundary().clone();
        *published = Some(transition.next);
        Ok(receipt)
    }
}

/// Opt-in, pin-sealed writer for the isolated two-position D=8 journal.
/// Separate namespace, record schema and full audited pin prevent legacy
/// recovery of this format. No method exposes the inner journal, bypasses
/// the writer lock or registers a route.
/// The evaluator is still the bounded first-maturity study, not general GD-08.
/// This boundary accepts full solved bodies only; do not attach the existing
/// retained-nonce RPC until its job protocol binds the complete startup pin.
pub struct AuthenticatedPulseHashMaturityJournal<'a> {
    journal: PulseHashMaturityJournal<'a>,
}

impl<'a> AuthenticatedPulseHashMaturityJournal<'a> {
    pub fn create(
        path: &Path,
        opening: FirstMaturity<'a>,
        startup: &AuthenticatedD8Startup<'_>,
    ) -> Result<Self, String> {
        let state = State::new_authenticated(opening, startup)?;
        let journal = PulseHashMaturityJournal::create_from_state(path, SEALED_STORE, state)?;
        Ok(Self { journal })
    }

    pub fn recover(
        path: &Path,
        opening: FirstMaturity<'a>,
        suffix: &[BlockEnvelopeV3],
        startup: &AuthenticatedD8Startup<'_>,
    ) -> Result<Self, String> {
        let state = State::new_authenticated(opening, startup)?;
        // The entire expected row inventory, including the pin, is audited.
        // Never import an unsealed journal or repair a missing pin on reopen.
        let journal =
            PulseHashMaturityJournal::recover_from_state(path, SEALED_STORE, state, suffix)?;
        Ok(Self { journal })
    }

    pub fn accepted_base(
        &self,
        startup: &AuthenticatedD8Startup<'_>,
    ) -> Result<PulseHashMaturityBase, String> {
        self.journal.with_audit(|state| {
            let base = state.base();
            base.require_sealed_startup(startup)?;
            Ok(base)
        })
    }

    pub fn submit(
        &self,
        startup: &AuthenticatedD8Startup<'_>,
        base: &PulseHashMaturityBase,
        block: &BlockEnvelopeV3,
    ) -> Result<Boundary, String> {
        self.commit(startup, base, |state| {
            state.advance(Step::Extend, block, encode(block)?)
        })
    }

    pub fn replace_terminal(
        &self,
        startup: &AuthenticatedD8Startup<'_>,
        base: &PulseHashMaturityBase,
        sibling: &BlockEnvelopeV3,
    ) -> Result<Boundary, String> {
        self.commit(startup, base, |state| {
            state.advance(Step::ReplaceTerminal, sibling, encode(sibling)?)
        })
    }

    pub fn replace_pair(
        &self,
        startup: &AuthenticatedD8Startup<'_>,
        base: &PulseHashMaturityBase,
        first: &BlockEnvelopeV3,
        second: &BlockEnvelopeV3,
    ) -> Result<Boundary, String> {
        self.commit(startup, base, |state| state.replace_pair(first, second))
    }

    fn commit(
        &self,
        startup: &AuthenticatedD8Startup<'_>,
        base: &PulseHashMaturityBase,
        prepare: impl FnOnce(&mut State<'a>) -> Result<(), String>,
    ) -> Result<Boundary, String> {
        self.journal.commit(base, |state| {
            state.base().require_sealed_startup(startup)?;
            prepare(state)
        })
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

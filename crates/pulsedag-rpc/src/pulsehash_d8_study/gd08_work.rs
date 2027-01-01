//! Mining work over the durable native v3 GD-08 history (#1410, #1466, #1628).
//!
//! The node derives the whole block and keeps it. A worker receives a header and
//! returns a job ID and a nonce, so it cannot change parents, target, body or state.
//!
//! A block that arrives while a worker is hashing does not void the work: in a DAG the
//! solved block is a valid sibling that a later block merges. Recent jobs therefore
//! stay open after the accepted state moves on, and after they are solved: another
//! nonce of the same job is another valid block, with a reward of its own. Repeating a
//! solution returns the first receipt, so a worker may retry when an answer is lost.
//!
//! This module owns no socket, clock or production identity, and no runtime
//! path constructs it. [`gd08_work_router`] maps it to HTTP for a caller to mount.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Mutex,
};

use pulsedag_core::{
    block_envelope_v3::BlockEnvelopeV3,
    gd08_mempool_v3::Gd08MempoolV3,
    header_v3::{compute_block_hash_v3, BlockHeaderV3},
    hybrid_mempool_v3::{
        AttemptedAuthorizationBudgetV3, DormantHybridMempoolAdmissionV3,
        DormantHybridMempoolRejectV3,
    },
    pow_v3::pulsehash_cpu_study::CpuProfile,
    types::Transaction,
};
use pulsedag_storage::{Gd08BaseV3, Gd08JournalError, Gd08JournalV3};
use sha3::{Digest, Sha3_256};

use super::PulseHashD8NonceSubmission;

mod http;
pub use http::{gd08_node_router, gd08_work_router, Gd08WorkHost};

/// Jobs kept open. The oldest is dropped beyond this.
const MAX_OPEN_JOBS: usize = 16;
/// Age at which a job is replaced to pick up spends that arrived after it.
const REFRESH_NS: u64 = 1_000_000_000;
/// Times the accepted state may move while one job is being built.
const BUILD_ATTEMPTS: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Gd08Work {
    pub chain_id: String,
    pub job_id: String,
    pub header: BlockHeaderV3,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Gd08WorkError {
    /// The job is unknown or too old.
    Stale,
    /// The nonce does not meet the job's target. The job stays open.
    InvalidProof,
    /// The local proposal or its block is not acceptable. Nothing was written.
    Rejected(String),
    /// The writer needs a replayed reopen, or the state kept moving.
    Unavailable(String),
}

impl From<Gd08JournalError> for Gd08WorkError {
    fn from(error: Gd08JournalError) -> Self {
        match error {
            Gd08JournalError::Stale => Self::Unavailable("accepted state keeps moving".into()),
            Gd08JournalError::Rejected(reason) => Self::Rejected(reason),
            Gd08JournalError::MissingParent => Self::Rejected("missing parent".into()),
            // A job that is far too old.
            Gd08JournalError::BelowFinality => Self::Stale,
            Gd08JournalError::Unavailable(reason) => Self::Unavailable(reason),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Gd08AdmissionError {
    Refused(DormantHybridMempoolRejectV3),
    Unavailable(Gd08WorkError),
}

impl From<Gd08WorkError> for Gd08AdmissionError {
    fn from(error: Gd08WorkError) -> Self {
        Self::Unavailable(error)
    }
}

struct Job {
    id: String,
    base: Gd08BaseV3,
    /// Clock and pool admissions when the job was built.
    built_ns: u64,
    admitted: u64,
    draft: BlockEnvelopeV3,
    /// Nonces already published from this job.
    solved: BTreeSet<u64>,
}

/// The block of an accepted solution. It is on disk.
#[derive(Debug, Clone)]
pub struct Gd08Solution {
    pub block: BlockEnvelopeV3,
    /// The same solution had been published before, so there is nothing new to relay.
    pub repeated: bool,
}

impl Job {
    fn work(&self) -> Gd08Work {
        Gd08Work {
            chain_id: self.draft.chain_id.clone(),
            job_id: self.id.clone(),
            header: self.draft.header.clone(),
        }
    }
}

pub struct Gd08WorkRpc<'a> {
    journal: Gd08JournalV3<'a>,
    profile: &'a CpuProfile,
    /// Newest last. Always locked before the journal.
    jobs: Mutex<VecDeque<Job>>,
    /// Locked after the jobs and before the journal.
    pool: Mutex<Gd08MempoolV3>,
}

impl<'a> Gd08WorkRpc<'a> {
    /// `profile` must be the one the journal was opened with.
    pub fn new(journal: Gd08JournalV3<'a>, profile: &'a CpuProfile) -> Result<Self, Gd08WorkError> {
        let pool = Gd08MempoolV3::new(journal.binding())
            .map_err(|error| Gd08WorkError::Unavailable(format!("{error:?}")))?;
        Ok(Self {
            journal,
            profile,
            jobs: Mutex::new(VecDeque::new()),
            pool: Mutex::new(pool),
        })
    }

    /// Verify and hold one canonical spend for later blocks. `budget` is the caller's
    /// single accounting window for signature checks.
    pub fn admit(
        &self,
        wire: &[u8],
        budget: &mut AttemptedAuthorizationBudgetV3,
    ) -> Result<DormantHybridMempoolAdmissionV3, Gd08AdmissionError> {
        let mut pool = self.pool()?;
        self.journal
            .read_ledger(|state, ledger| pool.admit(state, ledger, wire, budget))
            .map_err(Gd08WorkError::from)?
            .map_err(Gd08AdmissionError::Refused)
    }

    /// Spends still eligible at the published tip, even if mining has stopped.
    pub fn pending(&self) -> Result<usize, Gd08WorkError> {
        let pool = self.pool()?;
        Ok(self
            .journal
            .read_ledger(|state, ledger| pool.pending(state, ledger))?)
    }

    /// Hold the pool before the journal, as in admission and work selection.
    /// A peer can publish a block without taking the jobs lock.
    fn wallet_status(&self) -> Result<(Gd08BaseV3, usize), Gd08WorkError> {
        let pool = self.pool()?;
        Ok(self
            .journal
            .read_with_base(|state, ledger| pool.pending(state, ledger))?)
    }

    /// Spends admitted so far, whether or not they are still pending.
    pub fn admitted(&self) -> Result<u64, Gd08WorkError> {
        self.pool().map(|pool| pool.admitted())
    }

    /// The admissions so far and up to `limit` pending spends after admission `since`.
    /// See `Gd08MempoolV3::pending_since`.
    pub fn pending_since(
        &self,
        since: u64,
        limit: usize,
    ) -> Result<(u64, Vec<(u64, Transaction)>), Gd08WorkError> {
        let mut pool = self.pool()?;
        let spends = self
            .journal
            .read_ledger(|state, ledger| pool.pending_since(state, ledger, since, limit))?
            .map_err(|error| Gd08WorkError::Unavailable(format!("{error:?}")))?;
        Ok((pool.admitted(), spends))
    }

    /// The held spends with these witness identities.
    pub fn held(
        &self,
        ids: &BTreeSet<&str>,
    ) -> Result<BTreeMap<String, Transaction>, Gd08WorkError> {
        let pool = self.pool()?;
        let held = pool.held().filter(|(id, _)| ids.contains(id));
        Ok(held.map(|(id, tx)| (id.to_owned(), tx.clone())).collect())
    }

    /// Peer blocks go straight to the writer. Open jobs remain valid.
    pub fn journal(&self) -> &Gd08JournalV3<'a> {
        &self.journal
    }

    pub fn into_journal(self) -> Gd08JournalV3<'a> {
        self.journal
    }

    /// Work on the current accepted state, with the pending spends that settle in it.
    /// The same job is returned until that state changes, or until new spends arrive and
    /// the job is a second old. `now_ns` is the local clock. `claim` builds the reward
    /// claim for a block height; it runs under the job lock and must not call back.
    pub fn work(
        &self,
        now_ns: u64,
        mut claim: impl FnMut(u64) -> Result<Transaction, String>,
    ) -> Result<Gd08Work, Gd08WorkError> {
        let mut jobs = self.lock()?;
        for _ in 0..BUILD_ATTEMPTS {
            let (base, plan) = self.journal.mining_parents(now_ns)?;
            let mut pool = self.pool()?;
            let admitted = pool.admitted();
            let current = |job: &&Job| {
                job.base == base
                    && (job.admitted == admitted
                        || now_ns.saturating_sub(job.built_ns) < REFRESH_NS)
            };
            if let Some(job) = jobs.back().filter(current) {
                return Ok(job.work());
            }
            let candidates = self
                .journal
                .read_ledger(|state, ledger| pool.candidates(state, ledger))?
                .map_err(|error| Gd08WorkError::Unavailable(format!("{error:?}")))?;
            drop(pool);
            let claim = claim(plan.height).map_err(Gd08WorkError::Rejected)?;
            let draft = match self.journal.compose(
                &base,
                plan.parents,
                plan.timestamp_ns,
                claim,
                &candidates,
            ) {
                Err(Gd08JournalError::Stale) => continue,
                other => other?,
            };
            let job = Job {
                id: job_id(&base, &draft)?,
                base,
                built_ns: now_ns,
                admitted,
                draft,
                solved: BTreeSet::new(),
            };
            let work = job.work();
            jobs.push_back(job);
            if jobs.len() > MAX_OPEN_JOBS {
                jobs.pop_front();
            }
            return Ok(work);
        }
        Err(Gd08JournalError::Stale.into())
    }

    /// Check the nonce on the retained block and publish it.
    pub fn submit(
        &self,
        input: &PulseHashD8NonceSubmission,
    ) -> Result<Gd08Solution, Gd08WorkError> {
        let mut jobs = self.lock()?;
        let job = jobs
            .iter_mut()
            .find(|job| job.id == input.job_id)
            .ok_or(Gd08WorkError::Stale)?;
        let mut block = job.draft.clone();
        block.header.nonce = input.nonce;
        let proof = self
            .profile
            .evaluate_header(&block.header, block.header.difficulty)
            .map_err(|error| Gd08WorkError::Rejected(error.to_string()))?;
        if !proof.accepted {
            return Err(Gd08WorkError::InvalidProof);
        }
        block.hash = proof.block_hash;
        let repeated = job.solved.contains(&input.nonce);
        if !repeated {
            self.journal.accept(&block)?;
            job.solved.insert(input.nonce);
        }
        Ok(Gd08Solution { block, repeated })
    }

    fn pool(&self) -> Result<std::sync::MutexGuard<'_, Gd08MempoolV3>, Gd08WorkError> {
        self.pool
            .lock()
            .map_err(|_| Gd08WorkError::Unavailable("poisoned GD-08 mempool".into()))
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, VecDeque<Job>>, Gd08WorkError> {
        self.jobs
            .lock()
            .map_err(|_| Gd08WorkError::Unavailable("poisoned GD-08 jobs".into()))
    }
}

/// A correlation key only. It binds the unsolved block and the state it was built on.
fn job_id(base: &Gd08BaseV3, draft: &BlockEnvelopeV3) -> Result<String, Gd08WorkError> {
    let block = compute_block_hash_v3(&draft.header, &draft.chain_id)
        .map_err(|error| Gd08WorkError::Rejected(error.to_string()))?;
    let mut digest = Sha3_256::new();
    digest.update(b"PulseDAG/GD-08/mining-job/v1\0");
    digest.update(base.generation.to_le_bytes());
    digest.update(block.as_bytes());
    Ok(hex::encode(digest.finalize()))
}

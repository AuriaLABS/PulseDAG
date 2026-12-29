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
//! This module owns no socket, clock, mempool or production identity, and no runtime
//! path constructs it. [`gd08_work_router`] maps it to HTTP for a caller to mount.

use std::{
    collections::{BTreeSet, VecDeque},
    sync::Mutex,
};

use pulsedag_core::{
    block_envelope_v3::BlockEnvelopeV3,
    header_v3::{compute_block_hash_v3, BlockHeaderV3},
    pow_v3::pulsehash_cpu_study::CpuProfile,
    types::Transaction,
};
use pulsedag_storage::{Gd08BaseV3, Gd08JournalError, Gd08JournalV3};
use sha3::{Digest, Sha3_256};

use super::PulseHashD8NonceSubmission;

mod http;
pub use http::{gd08_work_router, Gd08WorkHost};

/// Jobs kept open. The oldest is dropped beyond this.
const MAX_OPEN_JOBS: usize = 16;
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
            Gd08JournalError::Unavailable(reason) => Self::Unavailable(reason),
        }
    }
}

struct Job {
    id: String,
    base: Gd08BaseV3,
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
}

impl<'a> Gd08WorkRpc<'a> {
    /// `profile` must be the one the journal was opened with.
    pub fn new(journal: Gd08JournalV3<'a>, profile: &'a CpuProfile) -> Self {
        Self {
            journal,
            profile,
            jobs: Mutex::new(VecDeque::new()),
        }
    }

    /// Peer blocks go straight to the writer. Open jobs remain valid.
    pub fn journal(&self) -> &Gd08JournalV3<'a> {
        &self.journal
    }

    pub fn into_journal(self) -> Gd08JournalV3<'a> {
        self.journal
    }

    /// Work on the current accepted state. The same job is returned until that state
    /// changes. `now_ns` is the local clock. `transactions` builds the body for a block
    /// height, reward claim first; it runs under the job lock and must not call back.
    pub fn work(
        &self,
        now_ns: u64,
        mut transactions: impl FnMut(u64) -> Result<Vec<Transaction>, String>,
    ) -> Result<Gd08Work, Gd08WorkError> {
        let mut jobs = self.lock()?;
        for _ in 0..BUILD_ATTEMPTS {
            let (base, plan) = self.journal.mining_parents(now_ns)?;
            if let Some(job) = jobs.back().filter(|job| job.base == base) {
                return Ok(job.work());
            }
            let body = transactions(plan.height).map_err(Gd08WorkError::Rejected)?;
            let draft = match self
                .journal
                .draft(&base, plan.parents, plan.timestamp_ns, body)
            {
                Err(Gd08JournalError::Stale) => continue,
                other => other?,
            };
            let job = Job {
                id: job_id(&base, &draft)?,
                base,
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

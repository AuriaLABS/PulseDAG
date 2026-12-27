//! Single-issuer bridge for the two-position D=8 study. This module owns
//! no socket, route, account, persistent store path or production identity.

use super::{AuthenticatedD8Startup, BlockHeaderV3, PulseHashD8NonceSubmission};
use pulsedag_core::{block_envelope_v3::BlockEnvelopeV3, types::Transaction};
use pulsedag_storage::{PulseHashMaturityJob, PulseHashMaturityJournal, PulseHashNonceError};
use std::sync::Mutex;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct PulseHashMaturityWork {
    pub chain_id: String,
    pub job_id: String,
    pub header: BlockHeaderV3,
}

/// Exclusive ownership prevents concurrent publication outside this service.
/// Always take the slot before entering the journal. Keep it until the
/// synchronous write and publication return, including on worker retries.
pub struct PulseHashMaturityRpc<'a> {
    journal: PulseHashMaturityJournal<'a>,
    startup: AuthenticatedD8Startup<'a>,
    slot: Mutex<Option<PulseHashMaturityJob>>,
}

impl<'a> PulseHashMaturityRpc<'a> {
    pub fn new(
        journal: PulseHashMaturityJournal<'a>,
        startup: AuthenticatedD8Startup<'a>,
    ) -> Result<Self, String> {
        journal.authenticated_accepted_base(&startup)?;
        Ok(Self {
            journal,
            startup,
            slot: Mutex::new(None),
        })
    }

    /// Ask the local issuer once per generation for the next timestamp and
    /// body. The callback runs under the slot lock and must not re-enter it.
    /// Requests from workers have no input to this selection.
    pub fn work(
        &self,
        issue: impl FnOnce(u64) -> Option<(u64, Vec<Transaction>)>,
    ) -> Result<Option<PulseHashMaturityWork>, String> {
        let mut slot = self.slot.lock().map_err(|_| "poisoned maturity RPC")?;
        let current = self.journal.authenticated_accepted_base(&self.startup)?;
        if slot.is_none() {
            let Some((timestamp_ns, transactions)) = issue(current.boundary().score) else {
                return Ok(None);
            };
            *slot = Some(self.journal.build_authenticated_job(
                &self.startup,
                timestamp_ns,
                transactions,
            )?);
        }
        let job = slot.as_ref().ok_or("missing maturity job")?;
        if job.accepted_base() != &current {
            return Err("maturity job no longer matches journal".into());
        }
        Ok(Some(PulseHashMaturityWork {
            chain_id: job.draft().chain_id.clone(),
            job_id: job.id().to_owned(),
            header: job.draft().header.clone(),
        }))
    }

    /// Return the committed envelope to the local owner. Only its hash is
    /// sent to a worker. No proof failure or stale retry retires fresh work.
    pub fn submit(
        &self,
        input: PulseHashD8NonceSubmission,
    ) -> Result<BlockEnvelopeV3, PulseHashNonceError> {
        let mut slot = self
            .slot
            .lock()
            .map_err(|_| PulseHashNonceError::Unavailable("poisoned maturity RPC".to_owned()))?;
        let job = slot.as_ref().ok_or(PulseHashNonceError::Stale)?;
        if input.job_id != job.id() {
            return Err(PulseHashNonceError::Stale);
        }
        let receipt = self.journal.submit_authenticated_nonce(
            &self.startup,
            job,
            &input.job_id,
            input.nonce,
        )?;
        let mut block = job.draft().clone();
        block.header.nonce = input.nonce;
        block.hash = receipt.tip;
        *slot = None;
        Ok(block)
    }

    pub fn into_journal(self) -> PulseHashMaturityJournal<'a> {
        self.journal
    }
}

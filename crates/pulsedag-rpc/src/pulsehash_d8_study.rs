//! Offline mining checks for the bounded matrix Q64 D=8 study.

use std::{collections::BTreeMap, path::Path};

use pulsedag_core::{
    candidate_context_v3::{
        preflight_authenticated_pulsehash_d8_candidate, preview_authenticated_pulsehash_d8_template,
    },
    header_v3::{compute_block_hash_v3, validate_block_header_v3_shape, BlockHeaderV3},
    native_ghostdag_policy_candidate_v3::{
        derive_pulsehash_d8_ghostdag_study, preview_pulsehash_d8_template_study,
    },
    pow_v3::pulsehash_cpu_study::{CpuJob, CpuProfile},
    pulsehash_startup_study::AuthenticatedD8Startup,
    retarget_context_v3::expected_difficulty_for_pulsehash_d8_selected_parent_v3_ns,
};
use pulsedag_storage::read_pulsehash_study_history;
use sha3::{Digest, Sha3_256};

mod maturity;
pub use maturity::{PulseHashMaturityRpc, PulseHashMaturityWork};
mod gd08_work;
pub use gd08_work::{
    gd08_node_router, gd08_work_router, Gd08AdmissionError, Gd08Solution, Gd08Work, Gd08WorkError,
    Gd08WorkHost, Gd08WorkRpc,
};

/// Verified header history for an offline RPC mining job. The caller supplies
/// the locally trusted study identity and expected tip.
pub struct PulseHashD8RpcHistory {
    profile: CpuProfile,
    tip: String,
    genesis: String,
    genesis_header: BlockHeaderV3,
    headers: Vec<BlockHeaderV3>,
    tip_header: BlockHeaderV3,
    expected_bits: u32,
    snapshot_pin: Option<SnapshotPin>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SnapshotPin {
    generation: u64,
    commitment: [u8; 32],
}

/// Server-held work bound to an independently pinned recovered history.
/// Submission payloads cannot construct or replace this trusted record.
pub struct PulseHashD8SnapshotJob {
    pin: SnapshotPin,
    header: BlockHeaderV3,
    id: String,
}

impl PulseHashD8SnapshotJob {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn template(&self) -> &BlockHeaderV3 {
        &self.header
    }
}

/// A worker identifies retained work and supplies a nonce. The service owns
/// the chain, history, block body and all remaining header fields.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PulseHashD8NonceSubmission {
    pub job_id: String,
    pub nonce: u64,
}

impl PulseHashD8RpcHistory {
    pub fn from_rocksdb(
        path: &Path,
        expected_generation: u64,
        chain_id: &str,
        genesis: &str,
        tip: &str,
    ) -> Result<Self, String> {
        let snapshot = read_pulsehash_study_history(path, expected_generation, tip)?;
        Self::from_headers(chain_id, genesis, tip, snapshot.genesis, snapshot.headers)
    }

    /// Verify the complete header set against a locally trusted history commitment.
    /// The caller must provision the commitment from the same source as generation and tip.
    pub fn from_rocksdb_pinned(
        path: &Path,
        expected_generation: u64,
        chain_id: &str,
        genesis: &str,
        tip: &str,
        expected_commitment: &[u8; 32],
    ) -> Result<Self, String> {
        let mut history = Self::from_rocksdb(path, expected_generation, chain_id, genesis, tip)?;
        if history.history_commitment(expected_generation)? != *expected_commitment {
            return Err("unexpected PulseHash study history commitment".to_owned());
        }
        history.snapshot_pin = Some(SnapshotPin {
            generation: expected_generation,
            commitment: *expected_commitment,
        });
        Ok(history)
    }

    /// Compute the offline header commitment for an already verified history.
    /// This does not pin the history or confer monetary acceptance.
    pub fn history_commitment(&self, generation: u64) -> Result<[u8; 32], String> {
        let chain = self.profile.chain_id();
        let hashes = self
            .headers
            .iter()
            .map(|header| compute_block_hash_v3(header, chain))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?;
        Ok(self.profile.history_commitment(
            &self.genesis,
            generation,
            &self.tip,
            hashes.iter().map(String::as_str).collect(),
        ))
    }

    pub fn from_headers(
        chain_id: &str,
        genesis: &str,
        tip: &str,
        genesis_header: BlockHeaderV3,
        input: Vec<BlockHeaderV3>,
    ) -> Result<Self, String> {
        let profile = CpuProfile::new(chain_id).map_err(|error| error.to_string())?;
        let evaluation =
            derive_pulsehash_d8_ghostdag_study(&profile, genesis, &genesis_header, &input)
                .map_err(|error| format!("validate PulseHash D=8 history: {error}"))?;
        let genesis = genesis.to_owned();
        let tip = tip.to_owned();
        let mut headers = BTreeMap::from([(genesis.clone(), genesis_header.clone())]);
        for header in &input {
            let hash =
                compute_block_hash_v3(header, chain_id).map_err(|error| error.to_string())?;
            headers.insert(hash, header.clone());
        }
        let tip_header = headers
            .get(&tip)
            .filter(|header| header.height != 0)
            .cloned()
            .ok_or_else(|| {
                "expected non-genesis tip is absent from the validated history".to_owned()
            })?;
        let selected = evaluation
            .blocks
            .into_iter()
            .map(|(id, meta)| (id, meta.selected_parent))
            .collect();
        let expected_bits = expected_difficulty_for_pulsehash_d8_selected_parent_v3_ns(
            &profile, &genesis, &tip, &headers, &selected,
        )
        .map_err(|error| format!("derive D=8 difficulty: {error:?}"))?
        .expected_bits;
        Ok(Self {
            profile,
            tip,
            genesis,
            genesis_header,
            headers: input,
            tip_header,
            expected_bits,
            snapshot_pin: None,
        })
    }

    pub fn expected_bits(&self) -> u32 {
        self.expected_bits
    }

    /// Fill the consensus-derived fields of an unpublished header for mining.
    /// The caller supplies the parent hashes, timestamp and commitment roots.
    pub fn build_template(&self, mut header: BlockHeaderV3) -> Result<BlockHeaderV3, String> {
        let (blue_score, bits) = self.job_parameters(&header)?;
        header.blue_score = blue_score;
        header.difficulty = bits;
        header.nonce = 0;
        validate_block_header_v3_shape(&header, self.profile.chain_id())
            .map_err(|error| error.to_string())?;
        Ok(header)
    }

    /// Derive the offline template from the authenticated identity and the
    /// independently pinned header snapshot. The caller-supplied state root
    /// is retained, not validated or authorized for monetary mining.
    /// The clock is an explicit study reference, not a live network clock.
    pub fn build_authenticated_snapshot_template(
        &self,
        startup: &AuthenticatedD8Startup<'_>,
        mut header: BlockHeaderV3,
        now_ns: u64,
    ) -> Result<BlockHeaderV3, String> {
        self.authenticated_snapshot_pin(startup)?;
        let binding = startup.binding();
        // Check the original shape before using a temporary unsealed preview.
        validate_block_header_v3_shape(&header, binding.chain_id())
            .map_err(|error| error.to_string())?;
        let root = std::mem::replace(&mut header.state_root, "00".repeat(32));
        header.nonce = 0;
        let preview = preview_authenticated_pulsehash_d8_template(
            startup,
            &self.genesis_header,
            &self.headers,
            &header,
            now_ns,
        )
        .map_err(|error| error.to_string())?;
        if preview.selected_parent != self.tip {
            return Err("PulseHash merge job differs from the verified tip".to_owned());
        }
        header.blue_score = preview.blue_score;
        header.difficulty = preview.expected_bits;
        header.state_root = root;
        Ok(header)
    }

    fn authenticated_snapshot_pin(
        &self,
        startup: &AuthenticatedD8Startup<'_>,
    ) -> Result<SnapshotPin, String> {
        let pin = self
            .snapshot_pin
            .ok_or_else(|| "PulseHash template requires pinned history".to_owned())?;
        let binding = startup.binding();
        if binding.chain_id() != self.profile.chain_id()
            || hex::encode(binding.genesis_hash()) != self.genesis
        {
            return Err("PulseHash template identity differs from pinned history".to_owned());
        }
        Ok(pin)
    }

    /// Retain authenticated, consensus-derived offline work. A nonzero root
    /// is required for a nonce job, but does not prove GD-08 monetary state.
    pub fn prepare_authenticated_snapshot_job(
        &self,
        startup: &AuthenticatedD8Startup<'_>,
        header: BlockHeaderV3,
        now_ns: u64,
    ) -> Result<PulseHashD8SnapshotJob, String> {
        let template = self.build_authenticated_snapshot_template(startup, header, now_ns)?;
        if template.state_root == "00".repeat(32) {
            return Err("PulseHash nonce job requires a sealed state root".to_owned());
        }
        self.retain_snapshot_job(template)
    }

    /// Resolve a nonce against the current authenticated snapshot. A worker
    /// supplies only the correlation ID and nonce, never the header or target.
    /// The caller provides a trusted clock; fixture clocks are offline only.
    /// This is a bounded header preflight, not an accepted-state transition.
    pub fn resolve_authenticated_snapshot_nonce(
        &self,
        startup: &AuthenticatedD8Startup<'_>,
        job: &PulseHashD8SnapshotJob,
        submission: &PulseHashD8NonceSubmission,
        now_ns: u64,
    ) -> Result<Option<BlockHeaderV3>, String> {
        let current = self.authenticated_snapshot_pin(startup)?;
        if current != job.pin || submission.job_id != job.id {
            return Ok(None);
        }
        let mut candidate = job.header.clone();
        candidate.nonce = submission.nonce;
        let hash = compute_block_hash_v3(&candidate, self.profile.chain_id())
            .map_err(|error| error.to_string())?;
        let verified = preflight_authenticated_pulsehash_d8_candidate(
            startup,
            &self.genesis_header,
            &self.headers,
            &candidate,
            &hash,
            now_ns,
        );
        match verified {
            Ok(preflight) if preflight.selected_parent == self.tip => Ok(Some(candidate)),
            _ => Ok(None),
        }
    }

    /// Build a job whose selected parent matches the externally pinned tip.
    pub fn prepare_job(&self, header: &BlockHeaderV3) -> Result<CpuJob<'_>, String> {
        let (blue_score, bits) = self.job_parameters(header)?;
        if header.blue_score != blue_score {
            return Err("PulseHash job differs from the derived blue score".to_owned());
        }
        self.profile
            .prepare(header, bits)
            .map_err(|error| error.to_string())
    }

    /// Retain the verified generation and complete history with a local template.
    pub fn prepare_snapshot_job(
        &self,
        header: &BlockHeaderV3,
    ) -> Result<PulseHashD8SnapshotJob, String> {
        if self.snapshot_pin.is_none() {
            return Err("PulseHash snapshot job requires pinned history".to_owned());
        }
        let mut template = header.clone();
        template.nonce = 0;
        self.prepare_job(&template)?;
        self.retain_snapshot_job(template)
    }

    fn retain_snapshot_job(
        &self,
        template: BlockHeaderV3,
    ) -> Result<PulseHashD8SnapshotJob, String> {
        let pin = self
            .snapshot_pin
            .ok_or_else(|| "PulseHash snapshot job requires pinned history".to_owned())?;
        let block = compute_block_hash_v3(&template, self.profile.chain_id())
            .map_err(|error| error.to_string())?;
        let mut digest = Sha3_256::new();
        digest.update(b"PulseDAG/PulseHash-D8/nonce-job-study/v1\0");
        digest.update(pin.generation.to_le_bytes());
        digest.update(pin.commitment);
        digest.update(block.as_bytes());
        Ok(PulseHashD8SnapshotJob {
            pin,
            header: template,
            id: hex::encode(digest.finalize()),
        })
    }

    /// Reconstruct header work locally. The job ID is a correlation key.
    /// The writer must still recheck the job and base before any commit.
    pub fn resolve_snapshot_nonce(
        &self,
        job: &PulseHashD8SnapshotJob,
        submission: &PulseHashD8NonceSubmission,
    ) -> Result<Option<BlockHeaderV3>, String> {
        if submission.job_id != job.id {
            return Ok(None);
        }
        let mut header = job.header.clone();
        header.nonce = submission.nonce;
        let valid = self.accepts_snapshot_submission(job, self.profile.chain_id(), &header)?;
        Ok(valid.then_some(header))
    }

    /// Check a retained job against the caller's current pinned history.
    /// Admission must serialize this check with accepted-state updates. This
    /// offline check neither refreshes the database nor writes accepted blocks.
    pub fn accepts_snapshot_submission(
        &self,
        job: &PulseHashD8SnapshotJob,
        chain_id: &str,
        header: &BlockHeaderV3,
    ) -> Result<bool, String> {
        let current = self
            .snapshot_pin
            .ok_or_else(|| "PulseHash snapshot job requires pinned history".to_owned())?;
        if current != job.pin {
            return Ok(false);
        }
        Ok(self
            .prepare_job(&job.header)?
            .accepts_submission(chain_id, header))
    }

    fn job_parameters(&self, header: &BlockHeaderV3) -> Result<(u64, u32), String> {
        if header.parents.len() > 1 {
            let preview = preview_pulsehash_d8_template_study(
                &self.profile,
                &self.genesis,
                &self.genesis_header,
                &self.headers,
                header,
            )
            .map_err(|error| error.to_string())?;
            if preview.selected_parent != self.tip {
                return Err("PulseHash merge job differs from the verified tip".to_owned());
            }
            return Ok((preview.blue_score, preview.expected_bits));
        }
        if header.parents.as_slice() != std::slice::from_ref(&self.tip)
            || Some(header.height) != self.tip_header.height.checked_add(1)
            || header.timestamp_ns <= self.tip_header.timestamp_ns
        {
            return Err("PulseHash study job must extend the verified tip".to_owned());
        }
        let blue_score = self
            .tip_header
            .blue_score
            .checked_add(1)
            .ok_or_else(|| "PulseHash study blue score overflow".to_owned())?;
        Ok((blue_score, self.expected_bits))
    }
}

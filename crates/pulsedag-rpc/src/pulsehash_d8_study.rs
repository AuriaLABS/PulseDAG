//! Offline mining checks for the bounded matrix Q64 D=8 study.

use std::{collections::BTreeMap, path::Path};

use pulsedag_core::{
    header_v3::{compute_block_hash_v3, validate_block_header_v3_shape, BlockHeaderV3},
    native_ghostdag_policy_candidate_v3::{
        derive_pulsehash_d8_ghostdag_study, preview_pulsehash_d8_template_study,
    },
    pow_v3::pulsehash_cpu_study::{CpuJob, CpuProfile},
    retarget_context_v3::expected_difficulty_for_pulsehash_d8_selected_parent_v3_ns,
};
use pulsedag_storage::read_pulsehash_study_history;
use sha3::{Digest, Sha3_256};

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
        let mut hashes = self
            .headers
            .iter()
            .map(|header| compute_block_hash_v3(header, chain))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?;
        hashes.sort_unstable();

        // The domain versions the D=8 study and this commitment format. The
        // genesis, tip and header IDs are fixed-width lowercase ASCII hex.
        let mut hasher = Sha3_256::new();
        hasher.update(b"PulseDAG/PulseHash-D8/history-study/v1\0");
        hasher.update((chain.len() as u32).to_le_bytes());
        hasher.update(chain.as_bytes());
        hasher.update(self.genesis.as_bytes());
        hasher.update(generation.to_le_bytes());
        hasher.update(self.tip.as_bytes());
        hasher.update((hashes.len() as u32).to_le_bytes());
        for hash in hashes {
            hasher.update(hash.as_bytes());
        }
        Ok(hasher.finalize().into())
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
        let pin = self
            .snapshot_pin
            .ok_or_else(|| "PulseHash snapshot job requires pinned history".to_owned())?;
        let mut template = header.clone();
        template.nonce = 0;
        self.prepare_job(&template)?;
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

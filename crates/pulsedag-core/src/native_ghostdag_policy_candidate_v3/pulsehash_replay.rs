//! Bounded PulseHash GHOSTDAG replay for the offline integration profile.

use super::*;
use crate::{
    header_v3::compute_block_hash_v3,
    pow_v3::K32_SETTLEMENT_CHAIN,
    retarget_v3::{
        expected_difficulty_for_d8_study_ns, expected_difficulty_for_v3_window_ns,
        V3BlueRetargetSample, PRODUCTION_V3_RETARGET_WINDOW,
    },
};

pub(super) const PULSEHASH_STUDY_K: usize = 3;
const SETTLEMENT_GENESIS: &str = "2f37698e62394c0a894b9613825aa2a2961c2d8a54c9f1a02461c274711fb73f";
const SETTLEMENT_K: usize = 32;
const MAX_SETTLEMENT_PARENTS: usize = 8;

// floor(2^320 / (T+1)). Starting at remainder 1, each step emits one
// quotient bit. T >= 1, so at most 320 bits are needed before accumulation.
pub(crate) fn scaled_work(bits: u32) -> Result<CandidateWork512, PulseError> {
    validate_v3_pow_target(bits)?;
    let mut divisor = CandidateWork512::default();
    for (i, chunk) in target_from_bits(bits).rchunks_exact(8).enumerate() {
        divisor.0[i] = u64::from_be_bytes(chunk.try_into().unwrap());
    }
    let one = CandidateWork512([1, 0, 0, 0, 0, 0, 0, 0]);
    divisor = divisor.checked_add(one)?;
    let mut remainder = one;
    let mut quotient = CandidateWork512::default();
    for _ in 0..320 {
        remainder.shift_left_one();
        quotient.shift_left_one();
        if remainder.compare(&divisor) != Ordering::Less {
            remainder = remainder.subtract(divisor);
            quotient.0[0] |= 1;
        }
    }
    Ok(quotient)
}

/// Reconstruct the selected parents from bounded matrix/Q64/D=8 study
/// ancestry under a locally expected genesis. The result is offline metadata.
#[cfg(feature = "pulsehash-study")]
pub fn derive_pulsehash_d8_ghostdag_study(
    profile: &crate::pow_v3::pulsehash_cpu_study::CpuProfile,
    genesis_hash: &str,
    genesis_header: &BlockHeaderV3,
    input: &[BlockHeaderV3],
) -> Result<CandidateGhostdagEvaluation, PulseError> {
    replay(
        profile.chain_id(),
        genesis_hash,
        genesis_header,
        input,
        64,
        8,
        |header| {
            let job = profile
                .prepare(header, header.difficulty)
                .map_err(|_| "header")?;
            Ok(job.meets_target(header.nonce))
        },
    )
    .map_err(invalid)
}

pub(super) fn replay(
    chain_id: &str,
    frozen_genesis_hash: &str,
    genesis_header: &BlockHeaderV3,
    input: &[BlockHeaderV3],
    precision: u32,
    divisor: i64,
    check_pow: impl Fn(&BlockHeaderV3) -> Result<bool, &'static str>,
) -> Result<CandidateGhostdagEvaluation, &'static str> {
    if input.is_empty() {
        return Err("budget");
    }
    replay_inner(
        chain_id,
        frozen_genesis_hash,
        genesis_header,
        input,
        precision,
        divisor,
        check_pow,
    )
}

// A genesis-only history is valid for an unmined preview, not for the
// existing mined-history study entry point above.
fn replay_inner(
    chain_id: &str,
    frozen_genesis_hash: &str,
    genesis_header: &BlockHeaderV3,
    input: &[BlockHeaderV3],
    precision: u32,
    divisor: i64,
    check_pow: impl Fn(&BlockHeaderV3) -> Result<bool, &'static str>,
) -> Result<CandidateGhostdagEvaluation, &'static str> {
    let computed = compute_block_hash_v3(genesis_header, chain_id).map_err(|_| "genesis")?;
    if computed != frozen_genesis_hash || genesis_header.height != 0 {
        return Err("untrusted root");
    }
    // Only the pinned integration chain may use the larger K and history.
    // The historical comparison profiles retain their original bounds.
    let k = if chain_id == K32_SETTLEMENT_CHAIN {
        if frozen_genesis_hash != SETTLEMENT_GENESIS || precision != 64 || divisor != 8 {
            return Err("wrong settlement profile");
        }
        if input.len() >= MAX_DORMANT_V3_DAG_HEADERS {
            return Err("budget");
        }
        if input
            .iter()
            .any(|h| h.parents.len() > MAX_SETTLEMENT_PARENTS)
        {
            return Err("settlement parent limit");
        }
        SETTLEMENT_K
    } else {
        if input.len() > 32 {
            return Err("budget");
        }
        PULSEHASH_STUDY_K
    };
    let genesis_id = frozen_genesis_hash.to_owned();
    let mut headers = BTreeMap::from([(genesis_id.clone(), genesis_header.clone())]);
    let mut keys = vec![(0, genesis_id)];
    for h in input {
        if !check_pow(h)? {
            return Err("proof");
        }
        let id = compute_block_hash_v3(h, chain_id).map_err(|_| "hash")?;
        if headers.insert(id.clone(), h.clone()).is_some() {
            return Err("duplicate");
        }
        keys.push((h.height, id));
    }
    for h in input {
        check_position(h, &headers)?;
    }
    keys.sort_unstable();
    let ordered = keys.into_iter().map(|(_, id)| id).collect();
    let credit = match precision {
        0 => candidate_work,
        64 => scaled_work,
        _ => return Err("precision"),
    };
    // Provisional metadata only. Check every selected history, including
    // both sides of the fork, before returning verified metadata.
    let trial =
        score_ordered(frozen_genesis_hash, &headers, ordered, k, credit).map_err(|_| "score")?;
    for (id, meta) in &trial.blocks {
        if id == frozen_genesis_hash {
            continue;
        }
        let mut samples = Vec::new();
        let mut current = meta.selected_parent.as_ref();
        while let Some(parent) = current {
            let h = &headers[parent];
            samples.push(V3BlueRetargetSample {
                blue_score: trial.blocks[parent].blue_score,
                ..h.into()
            });
            if samples.len() == PRODUCTION_V3_RETARGET_WINDOW {
                break;
            }
            current = trial.blocks[parent].selected_parent.as_ref();
        }
        let decision = match divisor {
            2 => {
                let samples: Vec<_> = samples.iter().map(|blue| blue.sample).collect();
                expected_difficulty_for_v3_window_ns(&samples)
            }
            8 => expected_difficulty_for_d8_study_ns(chain_id, &samples),
            _ => return Err("unsupported work divisor"),
        }
        .map_err(|_| "window")?;
        if decision.expected_bits != headers[id].difficulty {
            return Err("unexpected bits");
        }
    }
    Ok(trial)
}

fn check_position(
    header: &BlockHeaderV3,
    headers: &BTreeMap<BlockId, BlockHeaderV3>,
) -> Result<(), &'static str> {
    if header.parents.is_empty() {
        return Err("untrusted root");
    }
    let mut height = 0;
    for hash in &header.parents {
        let parent = headers.get(hash).ok_or("missing parent")?;
        if parent.timestamp_ns >= header.timestamp_ns {
            return Err("time");
        }
        height = height.max(parent.height);
    }
    if height.checked_add(1) != Some(header.height) {
        return Err("height");
    }
    Ok(())
}

#[cfg(feature = "pulsehash-study")]
pub struct PulseHashD8TemplateStudy {
    pub selected_parent: BlockId,
    pub blue_score: u64,
    pub expected_bits: u32,
}

/// Derive the selected parent and difficulty for one unmined template.
/// Authenticate every ancestor first and keep the preview out of that history.
#[cfg(feature = "pulsehash-study")]
pub fn preview_pulsehash_d8_template_study(
    profile: &crate::pow_v3::pulsehash_cpu_study::CpuProfile,
    genesis: &str,
    genesis_header: &BlockHeaderV3,
    input: &[BlockHeaderV3],
    candidate: &BlockHeaderV3,
) -> Result<PulseHashD8TemplateStudy, PulseError> {
    use crate::{
        header_v3::validate_block_header_v3_shape,
        retarget_context_v3::expected_difficulty_for_pulsehash_d8_selected_parent_v3_ns,
    };

    let chain = profile.chain_id();
    validate_block_header_v3_shape(candidate, chain)?;
    // Reserve room for genesis and the proposed child in the same graph.
    if chain == K32_SETTLEMENT_CHAIN
        && (candidate.parents.len() > MAX_SETTLEMENT_PARENTS
            || input.len() >= MAX_DORMANT_V3_DAG_HEADERS - 1)
    {
        return Err(invalid("settlement template budget"));
    }
    if chain != K32_SETTLEMENT_CHAIN && input.len() >= 32 {
        return Err(invalid("study template budget"));
    }
    let history = if input.is_empty() {
        replay_inner(chain, genesis, genesis_header, input, 64, 8, |_| {
            Err("unexpected non-genesis proof")
        })
        .map_err(invalid)?
    } else {
        derive_pulsehash_d8_ghostdag_study(profile, genesis, genesis_header, input)?
    };
    let genesis = genesis.to_owned();
    let mut headers = BTreeMap::from([(genesis.clone(), genesis_header.clone())]);
    for header in input {
        headers.insert(compute_block_hash_v3(header, chain)?, header.clone());
    }
    check_position(candidate, &headers).map_err(invalid)?;
    let mut ordered: Vec<_> = headers.keys().cloned().collect();
    ordered.sort_unstable_by_key(|id| (headers[id].height, id.clone()));

    // An empty ID cannot be referenced by valid headers. Append the preview
    // last. Its own work and committed score cannot influence GHOSTDAG history.
    let preview = String::new();
    headers.insert(preview.clone(), candidate.clone());
    ordered.push(preview.clone());
    let trial = score_ordered_inner(
        &genesis,
        &headers,
        ordered,
        history.k_trial,
        scaled_work,
        Some(&preview),
    )?;
    let metadata = &trial.blocks[&preview];
    let selected_parent = metadata
        .selected_parent
        .clone()
        .ok_or_else(|| invalid("template has no selected parent"))?;
    headers.remove(&preview);
    let selected = history
        .blocks
        .into_iter()
        .map(|(id, meta)| (id, meta.selected_parent))
        .collect();
    let expected_bits = expected_difficulty_for_pulsehash_d8_selected_parent_v3_ns(
        profile,
        &genesis,
        &selected_parent,
        &headers,
        &selected,
    )
    .map_err(|error| invalid(format!("D=8 template difficulty: {error:?}")))?
    .expected_bits;
    Ok(PulseHashD8TemplateStudy {
        selected_parent,
        blue_score: metadata.blue_score,
        expected_bits,
    })
}

//! Bounded PulseHash GHOSTDAG replay for the offline integration profile.

use super::*;
use crate::{
    header_v3::compute_block_hash_v3,
    retarget_v3::{
        expected_difficulty_for_pulsehash_d8_window_ns, expected_difficulty_for_v3_window_ns,
        V3RetargetSample, PRODUCTION_V3_RETARGET_WINDOW,
    },
};

pub(super) const PULSEHASH_STUDY_K: usize = 3;

// floor(2^320 / (T+1)). Starting at remainder 1, each step emits one
// quotient bit. T >= 1, so at most 320 bits are needed before accumulation.
pub(super) fn scaled_work(bits: u32) -> Result<CandidateWork512, PulseError> {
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
    let computed = compute_block_hash_v3(genesis_header, chain_id).map_err(|_| "genesis")?;
    if computed != frozen_genesis_hash || genesis_header.height != 0 {
        return Err("untrusted root");
    }
    if input.is_empty() || input.len() > 32 {
        return Err("budget");
    }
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
        let mut height = 0;
        if h.parents.is_empty() {
            return Err("untrusted root");
        }
        for hash in &h.parents {
            let parent = headers.get(hash).ok_or("missing parent")?;
            if parent.timestamp_ns >= h.timestamp_ns {
                return Err("time");
            }
            height = height.max(parent.height);
        }
        if height.checked_add(1) != Some(h.height) {
            return Err("height");
        }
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
    let trial = score_ordered(
        frozen_genesis_hash,
        &headers,
        ordered,
        PULSEHASH_STUDY_K,
        credit,
    )
    .map_err(|_| "score")?;
    for (id, meta) in &trial.blocks {
        if id == frozen_genesis_hash {
            continue;
        }
        let mut samples = Vec::new();
        let mut current = meta.selected_parent.as_ref();
        while let Some(parent) = current {
            let h = &headers[parent];
            samples.push(V3RetargetSample {
                timestamp_ns: h.timestamp_ns,
                bits: h.difficulty,
            });
            if samples.len() == PRODUCTION_V3_RETARGET_WINDOW {
                break;
            }
            current = trial.blocks[parent].selected_parent.as_ref();
        }
        let decision = match divisor {
            2 => expected_difficulty_for_v3_window_ns(&samples),
            8 => expected_difficulty_for_pulsehash_d8_window_ns(&samples),
            _ => return Err("unsupported work divisor"),
        }
        .map_err(|_| "window")?;
        if decision.expected_bits != headers[id].difficulty {
            return Err("unexpected bits");
        }
    }
    Ok(trial)
}

//! Bounded offline review AFTER staging. No admission or persistence token.
//! Caller-owned ancestry must be read from local accepted state under the
//! same writer lock used for any later transition; never use downloaded rows
//! as accepted ancestry. Re-run after restart or any generation change.
//!
//! This deliberately supports only a short zero-issuance/pre-maturity replay.
//! It cannot replace the maturity journal's ReplayCommitments or its replay.

use std::collections::{BTreeMap, BTreeSet};

use pulsedag_core::{
    block_envelope_v3::BlockEnvelopeV3,
    candidate_context_v3::{preflight_authenticated_pulsehash_d8_candidate, V3CandidatePreflight},
    errors::PulseError,
    native_gd08_hybrid_ordinary_trial_v3::{
        pulsehash::{inspect_pulsehash_d8_from_genesis, Projection},
        DormantGd08OrdinaryHypothesisV3,
    },
    pulsehash_startup_study::AuthenticatedD8Startup,
};

use super::{
    native_v3_candidate_staging::CandidateStaging,
    native_v3_sync_recovery_v1::NATIVE_V3_SYNC_MAX_STAGED_BYTES,
};

/// A diagnostic report, not authority to mark a block committed.
#[derive(Debug, Clone)]
pub struct D8CandidatePreflight {
    pub header: V3CandidatePreflight,
    pub projection: Projection,
}

fn invalid(message: &str) -> PulseError {
    PulseError::InvalidBlock(message.into())
}

/// Verify the reachable header closure for scheduling only. Unlike a staged
/// body, these headers have complete ancestry and locally derived targets.
/// Bodies/monetary membership still require independent local admission.
pub(crate) fn d8_header_order(
    binding: &pulsedag_core::ChainBindingV3,
    genesis_ns: u64,
    tip: &str,
    headers: &BTreeMap<String, pulsedag_core::header_v3::BlockHeaderV3>,
) -> Result<Vec<String>, PulseError> {
    use pulsedag_core::{
        genesis_v3::dormant_native_genesis_envelope_v3_ns, header_v3::compute_block_hash_v3,
        native_ghostdag_policy_candidate_v3::derive_pulsehash_d8_ghostdag_study,
        pow_v3::pulsehash_cpu_study::CpuProfile,
    };
    let genesis = dormant_native_genesis_envelope_v3_ns(binding.chain_id(), genesis_ns)?;
    if genesis.hash
        != binding
            .genesis_hash()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
        || headers.get(&genesis.hash) != Some(&genesis.header)
    {
        return Err(invalid("D8 scheduling genesis mismatch"));
    }
    let mut seen = BTreeSet::new();
    let mut pending = vec![tip.to_owned()];
    while let Some(hash) = pending.pop() {
        if !seen.insert(hash.clone()) {
            continue;
        }
        if seen.len() > 33 {
            return Err(invalid("D8 scheduling header budget exceeded"));
        }
        let header = headers
            .get(&hash)
            .ok_or_else(|| invalid("D8 scheduling parent missing"))?;
        if compute_block_hash_v3(header, binding.chain_id())? != hash {
            return Err(invalid("D8 scheduling header key mismatch"));
        }
        pending.extend(header.parents.iter().cloned());
    }
    if !seen.contains(&genesis.hash) {
        return Err(invalid("D8 scheduling root missing"));
    }
    let input = seen
        .iter()
        .filter(|hash| *hash != &genesis.hash)
        .map(|hash| headers[hash].clone())
        .collect::<Vec<_>>();
    if !input.is_empty() {
        derive_pulsehash_d8_ghostdag_study(
            &CpuProfile::new(binding.chain_id())?,
            &genesis.hash,
            &genesis.header,
            &input,
        )?;
    }
    let mut order = seen.into_iter().collect::<Vec<_>>();
    order.sort_unstable_by_key(|hash| (headers[hash].height, hash.clone()));
    Ok(order)
}

/// Derive selection/target from local ancestry, then replay complete hybrid
/// bodies with eligible-only accounting. Every branch is checked, including
/// red/conflicting spends. No caller-supplied opening coins, roles or target.
pub fn preflight_d8_staged_candidate(
    startup: &AuthenticatedD8Startup<'_>,
    local_ancestry: &BTreeMap<String, BlockEnvelopeV3>,
    candidate: &BlockEnvelopeV3,
    now_ns: u64,
) -> Result<D8CandidatePreflight, PulseError> {
    // At most 32 non-genesis blocks, counting the candidate. A long journal
    // MUST go through its separately audited replay; never truncate history.
    if local_ancestry.is_empty()
        || local_ancestry.len() > 32
        || local_ancestry.contains_key(&candidate.hash)
    {
        return Err(invalid(
            "D8 preflight requires bounded distinct local ancestry",
        ));
    }
    CandidateStaging::authenticated_d8(startup)
        .validate(candidate, startup.binding().chain_id())
        .map_err(|_| invalid("D8 candidate failed staging checks"))?;
    let root = startup
        .binding()
        .genesis_hash()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let genesis = local_ancestry
        .get(&root)
        .ok_or_else(|| invalid("D8 local genesis missing"))?;
    let mut remaining = NATIVE_V3_SYNC_MAX_STAGED_BYTES;
    for (key, block) in local_ancestry
        .iter()
        .chain(std::iter::once((&candidate.hash, candidate)))
    {
        if key != &block.hash {
            return Err(invalid("D8 local ancestry key mismatch"));
        }
        let bytes = serde_json::to_vec(block)
            .map_err(|_| invalid("D8 body encoding failed"))?
            .len();
        if bytes > super::native_v3_getblock_candidate_v1::NATIVE_V3_GETBLOCK_CANDIDATE_MAX_BYTES {
            return Err(invalid("D8 body frame budget exceeded"));
        }
        remaining = remaining
            .checked_sub(bytes)
            .ok_or_else(|| invalid("D8 local replay byte budget exceeded"))?;
    }
    let history = local_ancestry
        .iter()
        .filter(|(hash, _)| *hash != &root)
        .map(|(_, block)| block.header.clone())
        .collect::<Vec<_>>();
    let header = preflight_authenticated_pulsehash_d8_candidate(
        startup,
        &genesis.header,
        &history,
        &candidate.header,
        &candidate.hash,
        now_ns,
    )?;
    // A witness commitment is not authorization. Check both components
    // before monetary replay examines spend provenance and availability.
    for spend in candidate.transactions.iter().skip(1) {
        pulsedag_core::tx_v3::verify_transaction_authorization_v3(spend, startup.binding())?;
    }
    let mut complete = local_ancestry.clone();
    complete.insert(candidate.hash.clone(), candidate.clone());
    let projection = inspect_pulsehash_d8_from_genesis(
        startup.binding(),
        genesis.header.timestamp_ns,
        &candidate.hash,
        &complete,
        DormantGd08OrdinaryHypothesisV3::EligibleOnly,
    )?;
    Ok(D8CandidatePreflight { header, projection })
}

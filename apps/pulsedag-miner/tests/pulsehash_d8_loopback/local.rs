//! Worker-side replay. Only the test runner provisions this input. The HTTP
//! response has no authority over the opening, publication count or bodies.
use super::{json, Deserialize, Value, Work};
use pulsedag_core::{
    block_envelope_v3::BlockEnvelopeV3,
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    native_gd08_hybrid_ordinary_trial_v3::{
        pulsehash::{maturity::FirstMaturity, start_first_maturity_study},
        DormantGd08OrdinaryHypothesisV3,
    },
    pow_v3::pulsehash_cpu_study::CpuJob,
    ChainBindingV3, Transaction,
};
use std::{collections::BTreeMap, fs};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Proposal {
    pub timestamp_ns: u64,
    pub transactions: Vec<Transaction>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inputs {
    opening: Vec<BlockEnvelopeV3>,
    commitments: Value,
    proposals: [Proposal; 2],
}

pub(super) fn replay<'a>(
    binding: &'a ChainBindingV3,
    pins: &Value,
    join: usize,
) -> (FirstMaturity<'a>, [Proposal; 2]) {
    let input: Inputs = serde_json::from_slice(&fs::read("trusted.json").unwrap()).unwrap();
    let ns = pins["start"].as_u64().unwrap();
    let genesis = dormant_native_genesis_envelope_v3_ns(binding.chain_id(), ns).unwrap();
    assert_eq!(pins["genesis"], genesis.hash);
    assert_eq!(pins["join"], input.opening[join].hash);
    let mut fork = BTreeMap::from([(genesis.hash.clone(), genesis)]);
    for block in &input.opening[..=join] {
        assert!(fork.insert(block.hash.clone(), block.clone()).is_none());
    }
    let mut view = start_first_maturity_study(
        binding,
        ns,
        &input.opening[join].hash,
        &fork,
        DormantGd08OrdinaryHypothesisV3::EligibleOnly,
    )
    .unwrap();
    for block in &input.opening[join + 1..] {
        view.append(block).unwrap();
    }
    assert_eq!(view.boundary().score, 7200);
    assert_eq!(json!(view.commitments(1)), input.commitments);
    (view, input.proposals)
}

/// Exercise each refusal before handing any work to the CPU backend.
pub(super) fn check<'a>(
    view: &'a FirstMaturity<'_>,
    generation: u64,
    local: &BlockEnvelopeV3,
    work: &Work,
) -> CpuJob<'a> {
    let chain = &work.chain_id;
    let h = &work.header;
    let id = &work.job_id;
    let job = view
        .checked_worker_job(generation, local, chain, h, id)
        .unwrap();
    let foreign = if chain == pulsedag_core::pow_v3::K32_SETTLEMENT_CHAIN {
        "87d41b14c78954ef3074c5ce70ed7a23c1666156e12908d48afb905a48aebbc6"
    } else {
        pulsedag_core::pow_v3::K32_SETTLEMENT_CHAIN
    };
    assert!(view
        .checked_worker_job(generation, local, foreign, h, id)
        .is_err());
    let wrong_generation = view.prepare_job_id(generation + 1, local).unwrap();
    assert!(view
        .checked_worker_job(generation, local, chain, h, &wrong_generation)
        .is_err());

    // Both the replacement header and its ID are internally valid. They
    // still disagree with the independent local proposal for this slot.
    let other = view
        .build_draft(h.timestamp_ns + 1, local.transactions.clone())
        .unwrap();
    let other_id = view.prepare_job_id(generation, &other).unwrap();
    assert_ne!(&other_id, id);
    assert!(view
        .checked_worker_job(generation, local, chain, &other.header, &other_id)
        .is_err());
    for field in 0..4 {
        let mut altered = h.clone();
        match field {
            0 => altered.parents[0] = "11".repeat(32),
            1 => {
                altered.difficulty = if generation == 1 {
                    0x207e_5c90
                } else {
                    0x207f_ffff
                }
            }
            2 => altered.state_root = "22".repeat(32),
            _ => altered.nonce = 1,
        }
        assert!(view
            .checked_worker_job(generation, local, chain, &altered, id)
            .is_err());
    }
    println!(
        "D8_LOCAL {generation} {id} {:08x} 7",
        local.header.difficulty
    );
    job
}

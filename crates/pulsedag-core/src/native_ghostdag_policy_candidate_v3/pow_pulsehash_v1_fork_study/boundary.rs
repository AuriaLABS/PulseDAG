//! POW-01 (#1628): acceptance boundary, Q64 work and D=8 retarget against the
//! independent Python reference `scripts/pulsehash_boundary_d8_q64.py`.
//!
//! Three families stay separate. `comparison_*` exercises only the digest/target
//! function with synthetic digests at T-1, T and T+1. `real_headers_*` hashes
//! real v3 headers through the CPU study profile; those digests cannot land on T,
//! so the vectors are the nearest accepted and rejected nonces of a fixed scan.
//! `q64_*` and `d8_*` compare integer work and retarget rounding.
//! Test-only evidence: no admission, storage, identity or activation.

use super::super::pulsehash_replay::scaled_work;
use super::*;
use crate::{
    pow::target_from_bits,
    pow_v3::{pulsehash_cpu_study::CpuProfile, validate_v3_pow_target},
};

fn fixture() -> serde_json::Value {
    serde_json::from_str(include_str!(
        "../../../../../docs/fixtures/pulsehash_v1_1_boundary_d8_q64.json"
    ))
    .unwrap()
}

fn bits(value: &serde_json::Value) -> u32 {
    u32::from_str_radix(value.as_str().unwrap().trim_start_matches("0x"), 16).unwrap()
}

fn bytes32(value: &serde_json::Value) -> [u8; 32] {
    hex::decode(value.as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap()
}

#[test]
fn fixture_pins_the_selected_d8_work_rules() {
    let rules = include_bytes!("../../../../../docs/fixtures/pulsehash_v1_1_work_profile_d8.txt");
    let digest = hex::encode(Sha256::digest(rules));
    assert_eq!(fixture()["work_rules_sha256"], digest.as_str());
}

/// Comparison function only: digest T-1 and T accept, T+1 rejects, for every
/// canonical interior target (and the labelled edges). Python computed the
/// same decision with integer `<=`.
#[test]
fn comparison_function_accepts_through_t_and_rejects_t_plus_one() {
    let rows = fixture()["comparison"].as_array().unwrap().clone();
    let mut interior = 0;
    for row in &rows {
        let b = bits(&row["bits"]);
        validate_v3_pow_target(b).unwrap();
        let target = target_from_bits(b);
        assert_eq!(hex::encode(target), row["target"].as_str().unwrap());
        let digest = bytes32(&row["digest"]);
        let offset = row["offset"].as_i64().unwrap();
        let expected = row["accepted"].as_bool().unwrap();
        assert_eq!(expected, offset <= 0);
        assert_eq!(
            compare_pow_hash_to_target(&digest, &target),
            expected,
            "{b:#010x} offset {offset}"
        );
        if row["kind"] == "interior" {
            interior += 1;
            assert!(target > target_from_bits(crate::retarget::CONSENSUS_MIN_TARGET_BITS));
            assert!(target < target_from_bits(crate::retarget::CONSENSUS_POW_LIMIT_BITS));
        }
    }
    assert_eq!(interior, 15);
    assert_eq!(rows.len(), 21);
}

/// Real headers through the node's PulseHash CPU profile: same digest as the
/// Python oracle, and the header decision equals the comparison at T. The
/// rejected vector also fails `verify_header`; the accepted one passes.
#[test]
fn real_headers_apply_the_same_comparison_at_an_interior_target() {
    let fixture = fixture();
    let headers = &fixture["headers"];
    let b = bits(&headers["bits"]);
    let target = target_from_bits(b);
    let mut seen = [false; 2];
    for row in headers["vectors"].as_array().unwrap() {
        let chain = row["chain_id"].as_str().unwrap();
        let header: BlockHeaderV3 = serde_json::from_value(row["header"].clone()).unwrap();
        assert_eq!(header.difficulty, b);
        assert_eq!(
            hex::encode(v3_pow_preimage_bytes(&header, chain).unwrap()),
            row["pre_pow_hex"].as_str().unwrap()
        );
        let profile = CpuProfile::new(chain).unwrap();
        let evaluation = profile.evaluate_header(&header, b).unwrap();
        assert_eq!(evaluation.digest, bytes32(&row["digest"]));
        let accepted = row["accepted"].as_bool().unwrap();
        assert_eq!(evaluation.accepted, accepted);
        assert_eq!(
            compare_pow_hash_to_target(&evaluation.digest, &target),
            accepted
        );
        assert_eq!(profile.verify_header(&header, b).is_ok(), accepted);
        // The job must refuse a target other than the selected-parent bits.
        assert!(profile.evaluate_header(&header, b - 1).is_err());
        seen[usize::from(accepted)] = true;
    }
    assert_eq!(seen, [true; 2]);
}

/// Q64 and Q0 credits for each listed target, their checked sum, and the
/// adjacent pair that Q0 cannot distinguish.
#[test]
fn q64_work_matches_the_independent_integer_table() {
    let fixture = fixture();
    let work = &fixture["work_q64"];
    let mut total = CandidateWork512::default();
    for row in work["rows"].as_array().unwrap() {
        let b = bits(&row["bits"]);
        let q64 = scaled_work(b).unwrap();
        let q0 = candidate_work(b).unwrap();
        assert_eq!(
            q64.decimal(),
            row["work_q64"].as_str().unwrap(),
            "{b:#010x}"
        );
        assert_eq!(q0.decimal(), row["work_q0"].as_str().unwrap(), "{b:#010x}");
        assert_eq!(
            format!("{:016x}", q64.0[0]),
            row["q64_fraction_hex"].as_str().unwrap()
        );
        assert_eq!(q64.0[1..], q0.0[..7]);
        total = total.checked_add(q64).unwrap();
    }
    assert_eq!(total.decimal(), work["checked_sum_q64"].as_str().unwrap());
    let adjacent = work["adjacent_q0_collision"].as_array().unwrap();
    let (a, b) = (bits(&adjacent[0]["bits"]), bits(&adjacent[1]["bits"]));
    assert_eq!(candidate_work(a).unwrap(), candidate_work(b).unwrap());
    assert_eq!(
        scaled_work(a).unwrap().decimal(),
        adjacent[0]["work_q64"].as_str().unwrap()
    );
    assert_eq!(
        scaled_work(b).unwrap().decimal(),
        adjacent[1]["work_q64"].as_str().unwrap()
    );
    assert_eq!(
        scaled_work(b).unwrap().compare(&scaled_work(a).unwrap()),
        Ordering::Greater
    );
}

/// D=8 decision for each window: mean (rounded down), damped multiplier and
/// compact next bits, including deadband edges, truncation toward zero, the
/// unreachable 8000 clamp and easing ceiling versus hardening floor.
#[test]
fn d8_retarget_rounding_matches_the_independent_reference() {
    let fixture = fixture();
    let d8 = &fixture["retarget_d8"];
    let rows = d8["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 21);
    for row in rows {
        let name = row["name"].as_str().unwrap();
        let samples: Vec<V3RetargetSample> = row["samples"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| V3RetargetSample {
                timestamp_ns: s["timestamp_ns"].as_str().unwrap().parse().unwrap(),
                bits: bits(&s["bits"]),
            })
            .collect();
        let decision = expected_difficulty_for_pulsehash_d8_window_ns(&samples).unwrap();
        assert_eq!(
            decision.average_interval_ns,
            row["mean_ns"].as_u64().unwrap(),
            "{name}"
        );
        assert_eq!(
            decision.work_multiplier_bps,
            row["multiplier_bps"].as_u64().unwrap(),
            "{name}"
        );
        assert_eq!(decision.expected_bits, bits(&row["next_bits"]), "{name}");
        assert_eq!(decision.observed_intervals, samples.len() - 1, "{name}");
    }
    assert_eq!(d8["notes"]["min_reachable_multiplier"], 8750);
    // D=2 must differ on the truncation case, so this file really tests D=8.
    let case = rows
        .iter()
        .find(|r| r["name"] == "deadband-lower-out-9199-trunc-not-floor")
        .unwrap();
    let samples: Vec<V3RetargetSample> = case["samples"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| V3RetargetSample {
            timestamp_ns: s["timestamp_ns"].as_str().unwrap().parse().unwrap(),
            bits: bits(&s["bits"]),
        })
        .collect();
    assert_ne!(
        expected_difficulty_for_v3_window_ns(&samples)
            .unwrap()
            .work_multiplier_bps,
        case["multiplier_bps"].as_u64().unwrap()
    );
}

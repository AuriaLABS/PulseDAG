//! NIST ACVP-Server ML-DSA-65 vectors (pure external interface).
//!
//! The vector files are extracted, unmodified expected results from
//! usnistgov/ACVP-Server (see the `source` block in each file). They were not generated
//! by this implementation, so passing them is an independent check of the `fips204` wrapper.

use pulsedag_crypto::ml_dsa_65;
use serde_json::Value;

fn load(name: &str) -> Value {
    let path = format!("{}/tests/vectors/{name}", env!("CARGO_MANIFEST_DIR"));
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("parse {path}: {e}"))
}

fn hex_field(case: &Value, key: &str) -> Vec<u8> {
    let s = case[key]
        .as_str()
        .unwrap_or_else(|| panic!("missing {key} in tcId {}", case["tcId"]));
    hex::decode(s).unwrap_or_else(|e| panic!("bad hex {key}: {e}"))
}

fn tc(case: &Value) -> String {
    format!("tcId {}", case["tcId"])
}

#[test]
fn keygen_matches_acvp_vectors() {
    let doc = load("ml_dsa_65_keygen.json");
    let cases = doc["cases"].as_array().expect("cases");
    assert_eq!(cases.len(), 25, "vector count changed");
    for case in cases {
        let seed: [u8; 32] = hex_field(case, "seed").try_into().expect("seed length");
        let (pk, sk) = ml_dsa_65::keygen_from_seed(&seed);
        assert_eq!(
            pk.as_slice(),
            hex_field(case, "pk").as_slice(),
            "pk mismatch, {}",
            tc(case)
        );
        assert_eq!(
            sk.as_slice(),
            hex_field(case, "sk").as_slice(),
            "sk mismatch, {}",
            tc(case)
        );
    }
}

#[test]
fn siggen_matches_acvp_vectors() {
    let doc = load("ml_dsa_65_siggen_external_pure.json");
    let cases = doc["cases"].as_array().expect("cases");
    assert_eq!(cases.len(), 30, "vector count changed");
    for case in cases {
        let rnd: [u8; 32] = if case["deterministic"].as_bool().unwrap_or(false) {
            [0u8; 32]
        } else {
            hex_field(case, "rnd").try_into().expect("rnd length")
        };
        let sig = ml_dsa_65::sign_with_rnd(
            &hex_field(case, "sk"),
            &rnd,
            &hex_field(case, "message"),
            &hex_field(case, "context"),
        )
        .unwrap_or_else(|e| panic!("sign failed, {}: {e}", tc(case)));
        assert_eq!(
            sig.as_slice(),
            hex_field(case, "signature").as_slice(),
            "signature mismatch, {}",
            tc(case)
        );
    }
}

#[test]
fn sigver_matches_acvp_vectors_including_negative_cases() {
    let doc = load("ml_dsa_65_sigver_external_pure.json");
    let cases = doc["cases"].as_array().expect("cases");
    assert_eq!(cases.len(), 15, "vector count changed");
    let mut negatives = 0;
    for case in cases {
        let expected = case["testPassed"].as_bool().expect("testPassed");
        if !expected {
            negatives += 1;
        }
        let got = ml_dsa_65::verify(
            &hex_field(case, "pk"),
            &hex_field(case, "message"),
            &hex_field(case, "context"),
            &hex_field(case, "signature"),
        );
        assert_eq!(got, expected, "verify result mismatch, {}", tc(case));
    }
    assert!(negatives > 0, "vector set must include rejected signatures");
}

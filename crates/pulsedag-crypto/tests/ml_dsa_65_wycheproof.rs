//! C2SP Project Wycheproof ML-DSA-65 vectors (PQ-02).
//!
//! Wycheproof targets implementation bugs that ACVP does not: non-canonical and
//! repeated hint encodings, infinity-norm violations, zero public keys, wrong
//! lengths and over-long contexts. Fields are unmodified from upstream; see the
//! `source` block in each vector file.

use pulsedag_crypto::ml_dsa_65;
use serde_json::Value;

fn load(name: &str) -> Value {
    let path = format!("{}/tests/vectors/{name}", env!("CARGO_MANIFEST_DIR"));
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("parse {path}: {e}"))
}

fn hex_of(v: &Value, key: &str) -> Vec<u8> {
    let s = v[key].as_str().unwrap_or("");
    hex::decode(s).unwrap_or_else(|e| panic!("bad hex in {key}: {e}"))
}

fn has_flag(t: &Value, flag: &str) -> bool {
    t["flags"]
        .as_array()
        .is_some_and(|f| f.iter().any(|x| x.as_str() == Some(flag)))
}

#[test]
fn wycheproof_verify_all_210_cases() {
    let doc = load("wycheproof_ml_dsa_65_verify.json");
    let mut total = 0;
    let mut invalid = 0;
    let mut saw_repeated_hint_tc19 = false;
    let mut hint_encoding_rejected = 0;

    for group in doc["groups"].as_array().expect("groups") {
        let pk = hex_of(group, "pk");
        for t in group["tests"].as_array().expect("tests") {
            total += 1;
            let expected = match t["result"].as_str() {
                Some("valid") => true,
                Some("invalid") => false,
                other => panic!("unexpected result {other:?} in tcId {}", t["tcId"]),
            };
            let got =
                ml_dsa_65::verify(&pk, &hex_of(t, "msg"), &hex_of(t, "ctx"), &hex_of(t, "sig"));
            assert_eq!(
                got, expected,
                "tcId {} ({}) flags {}",
                t["tcId"], t["comment"], t["flags"]
            );
            if !expected {
                invalid += 1;
                if has_flag(t, "InvalidHintsEncoding") {
                    hint_encoding_rejected += 1;
                }
            }
            if t["tcId"].as_i64() == Some(19) {
                assert!(!expected, "tcId 19 must be an invalid case");
                saw_repeated_hint_tc19 = true;
            }
        }
    }

    assert_eq!(total, 210, "vector count changed");
    assert_eq!(invalid, 131, "invalid-case count changed");
    assert!(saw_repeated_hint_tc19, "repeated-hint case tcId 19 missing");
    assert_eq!(
        hint_encoding_rejected, 9,
        "all non-canonical hint encodings must be rejected"
    );
}

#[test]
fn wycheproof_sign_from_seed_is_byte_exact() {
    let doc = load("wycheproof_ml_dsa_65_sign_seed.json");
    let mut signed = 0;
    let mut rejected = 0;
    let mut randomized = 0;

    for group in doc["groups"].as_array().expect("groups") {
        // Wrong-length seeds (tcId 91-93) cannot be represented: the API takes `&[u8; 32]`,
        // so the type system refuses them before any signing. They must all be invalid cases.
        let Ok(seed) = <[u8; 32]>::try_from(hex_of(group, "seed")) else {
            for t in group["tests"].as_array().expect("tests") {
                assert_eq!(t["result"].as_str(), Some("invalid"), "tcId {}", t["tcId"]);
                assert!(
                    has_flag(t, "IncorrectPrivateKeyLength"),
                    "tcId {}",
                    t["tcId"]
                );
                rejected += 1;
            }
            continue;
        };
        let (pk, sk) = ml_dsa_65::keygen_from_seed(&seed);
        assert_eq!(
            pk.as_slice(),
            hex_of(group, "pk").as_slice(),
            "keygen pk mismatch"
        );

        for t in group["tests"].as_array().expect("tests") {
            let res =
                ml_dsa_65::sign_with_rnd(&sk, &[0u8; 32], &hex_of(t, "msg"), &hex_of(t, "ctx"));
            match t["result"].as_str() {
                Some("valid") => {
                    let sig = res.unwrap_or_else(|e| panic!("tcId {}: {e}", t["tcId"]));
                    let expected = hex_of(t, "sig");
                    if has_flag(t, "Randomized") {
                        // Hedged signature with unpublished randomness: it cannot be
                        // reproduced byte for byte, so the published signature must verify.
                        assert!(
                            ml_dsa_65::verify(&pk, &hex_of(t, "msg"), &hex_of(t, "ctx"), &expected),
                            "randomized signature must verify, tcId {}",
                            t["tcId"]
                        );
                        randomized += 1;
                    } else {
                        assert!(
                            sig.as_slice() == expected.as_slice(),
                            "deterministic signature mismatch, tcId {} ({})",
                            t["tcId"],
                            t["comment"]
                        );
                    }
                    assert!(ml_dsa_65::verify(
                        &pk,
                        &hex_of(t, "msg"),
                        &hex_of(t, "ctx"),
                        &sig
                    ));
                    signed += 1;
                }
                Some("invalid") => {
                    assert!(
                        res.is_err(),
                        "tcId {} ({}) must be refused",
                        t["tcId"],
                        t["comment"]
                    );
                    rejected += 1;
                }
                other => panic!("unexpected result {other:?}"),
            }
        }
    }

    assert_eq!(signed, 84, "valid signing-case count changed");
    assert_eq!(rejected, 4, "invalid signing-case count changed");
    assert_eq!(randomized, 1, "randomized-case count changed");
}

//! Internal audit (#1601, owner direction 2026-12-08): Ed25519 edge cases of the
//! hybrid AND verifier are consensus rules, so their outcomes are pinned here.
//!
//! `verify_hybrid` checks Ed25519 (`verify_strict`, ed25519-dalek, PQ-04 D6) before
//! ML-DSA-65. Each case is given a valid ML-DSA-65 signature over the same
//! message, so the hybrid outcome is exactly the Ed25519 outcome; the test also
//! asserts that it equals a direct `verify_strict` call. Any dependency upgrade or
//! backend (serial, AVX2, other) that changes one outcome fails here and needs a
//! consensus review, because nodes disagreeing on one signature split the chain.
//!
//! Third-party vectors, copied byte for byte (Apache-2.0), pinned by SHA-256:
//! - `wycheproof_ed25519_test.json`: C2SP/wycheproof `testvectors_v1/ed25519_test.json`
//!   at commit c0cfeee0654850a5f407628a00381e6e685227cd (210 tests).
//! - `speccheck_cases.txt`: novifinancial/ed25519-speccheck `cases.txt` at commit
//!   65519336fda78a3d016e947df6d82848aca0c9da (12 cases, Chalkias et al. 2020).

use ed25519_dalek::{Signature, VerifyingKey};
use pulsedag_core::{
    hybrid_authorization::{verify_hybrid, HybridAuthSignature, HYBRID_AUTH_FIPS_CONTEXT},
    ml_dsa_65,
};
use sha2::{Digest, Sha256};

const WYCHEPROOF: &str = include_str!("vectors/ed25519/wycheproof_ed25519_test.json");
const WYCHEPROOF_SHA256: &str = "ea80ffebac085e21cb9d3e903e7fa2b448d96702da5b31f061d0b83b430b74b3";
const SPECCHECK: &str = include_str!("vectors/ed25519/speccheck_cases.txt");
const SPECCHECK_SHA256: &str = "db14ccd6953ffa79c81586da8f4ab41dd893f7efd07af97d027a27c179b3ab6b";

/// Hybrid outcome with a valid ML-DSA-65 component; also checks that it equals the
/// direct Ed25519 `verify_strict` outcome, so the result is attributable to Ed25519.
fn hybrid_ed25519_outcome(pk: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    let (ml_pk, ml_sk) = ml_dsa_65::keygen_from_seed(&[7; 32]);
    let ml_sig = ml_dsa_65::sign_with_rnd(&ml_sk, &[0; 32], msg, HYBRID_AUTH_FIPS_CONTEXT)
        .expect("ML-DSA-65 signs");
    let (Ok(pk), Ok(sig)) = (<[u8; 32]>::try_from(pk), <[u8; 64]>::try_from(sig)) else {
        return false; // wrong lengths never reach the verifier in the wire format
    };
    let hybrid = verify_hybrid(
        &pk,
        &ml_pk,
        msg,
        &HybridAuthSignature {
            ed25519: sig,
            ml_dsa_65: ml_sig.to_vec(),
        },
    );
    let direct = VerifyingKey::from_bytes(&pk)
        .map(|vk| vk.verify_strict(msg, &Signature::from_bytes(&sig)).is_ok())
        .unwrap_or(false);
    assert_eq!(hybrid, direct, "hybrid outcome must be the Ed25519 outcome");
    hybrid
}

fn sha256_hex(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

#[test]
fn wycheproof_ed25519_outcomes_are_pinned() {
    assert_eq!(
        sha256_hex(WYCHEPROOF),
        WYCHEPROOF_SHA256,
        "vector file changed"
    );
    let doc: serde_json::Value = serde_json::from_str(WYCHEPROOF).expect("json");
    assert_eq!(doc["numberOfTests"], 210);
    let (mut valid, mut invalid, mut small_order, mut mixed_order) = (0, 0, 0, 0);
    for group in doc["testGroups"].as_array().expect("groups") {
        let pk = hex::decode(group["publicKey"]["pk"].as_str().expect("pk")).expect("hex");
        for case in group["tests"].as_array().expect("tests") {
            let id = case["tcId"].as_u64().expect("tcId");
            let msg = hex::decode(case["msg"].as_str().expect("msg")).expect("hex");
            let sig = hex::decode(case["sig"].as_str().expect("sig")).expect("hex");
            let flags: Vec<&str> = case["flags"]
                .as_array()
                .expect("flags")
                .iter()
                .map(|f| f.as_str().expect("flag"))
                .collect();
            let got = hybrid_ed25519_outcome(&pk, &msg, &sig);
            let expected = match (case["result"].as_str().expect("result"), flags.as_slice()) {
                ("valid", _) => {
                    valid += 1;
                    true
                }
                ("invalid", _) => {
                    invalid += 1;
                    false
                }
                // Pinned policy for Wycheproof's "acceptable" cases:
                // small-order keys are rejected (verify_strict weak-key check);
                ("acceptable", ["SmallOrderPublicKey"]) => {
                    small_order += 1;
                    false
                }
                // mixed-order keys (prime-order part plus torsion) verify under
                // the cofactorless equation. Wallets derive prime-order keys only,
                // and the address commits to the key, so only the key's own
                // holder can use one; what matters for consensus is that every
                // node agrees.
                ("acceptable", ["MixedOrderPublicKey"]) => {
                    mixed_order += 1;
                    true
                }
                other => panic!("tcId {id}: unpinned Wycheproof category {other:?}"),
            };
            assert_eq!(got, expected, "tcId {id} {flags:?}: outcome changed");
        }
    }
    assert_eq!((valid, invalid, small_order, mixed_order), (117, 64, 8, 21));
}

#[test]
fn speccheck_outcomes_match_dalek_strict() {
    assert_eq!(
        sha256_hex(SPECCHECK),
        SPECCHECK_SHA256,
        "vector file changed"
    );
    let lines: Vec<&str> = SPECCHECK.lines().collect();
    assert_eq!(lines[0], "12");
    // Upstream results.md, row "Dalek strict": only case 3 verifies. Cases 0-2
    // small-order A or R, 4-5 mixed-order A/R (cofactored vs cofactorless),
    // 6-7 non-canonical S, 8-9 non-canonical R, 10-11 non-canonical A.
    let expected = [
        false, false, false, true, false, false, false, false, false, false, false, false,
    ];
    let field = |line: &str, key: &str| {
        let (name, value) = line.split_once('=').expect("key=value");
        assert_eq!(name, key);
        hex::decode(value).expect("hex")
    };
    let cases: Vec<&[&str]> = lines[1..].chunks(3).collect();
    assert_eq!(cases.len(), 12);
    for (i, case) in cases.iter().enumerate() {
        let got = hybrid_ed25519_outcome(
            &field(case[1], "pbk"),
            &field(case[0], "msg"),
            &field(case[2], "sig"),
        );
        assert_eq!(got, expected[i], "speccheck case {i}: outcome changed");
    }
}

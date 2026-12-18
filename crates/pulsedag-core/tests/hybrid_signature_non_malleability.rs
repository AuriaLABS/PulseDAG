//! Internal audit (owner direction 2026-12-08, #1601): byte-level
//! non-malleability of the hybrid Ed25519 AND ML-DSA-65 signature.
//!
//! Native-v3 witness roots and wtxids commit the exact signature bytes. If a
//! third party could turn a valid signature into a different valid signature
//! for the same message and key, it could re-commit an authorized spend under
//! another witness identity without the key. These tests pin that no single
//! bit change of either component verifies, and that the ML-DSA-65 hint field
//! has exactly one accepted encoding (FIPS 204 Algorithm 21 `HintBitUnpack`),
//! the classic lax-decoder malleability.
//!
//! Evidence only: not an external review and not PQ-12.

use ed25519_dalek::SigningKey;
use pulsedag_core::{
    hybrid_authorization::{sign_hybrid, verify_hybrid, HybridAuthSignature},
    ml_dsa_65,
};

// FIPS 204 Table 1, ML-DSA-65: lambda = 192, k = 6, omega = 55.
const C_TILDE_BYTES: usize = 192 / 4;
const K: usize = 6;
const OMEGA: usize = 55;
const HINT_OFFSET: usize = ml_dsa_65::SIGNATURE_BYTES - (OMEGA + K);

struct Keys {
    ed_public: [u8; 32],
    ml_public: Vec<u8>,
}

fn signed(seed: u8, message: &[u8]) -> (Keys, HybridAuthSignature) {
    let ed_secret = [seed; 32];
    let (ml_public, ml_secret) = ml_dsa_65::keygen_from_seed(&[seed ^ 0xa5; 32]);
    let keys = Keys {
        ed_public: SigningKey::from_bytes(&ed_secret)
            .verifying_key()
            .to_bytes(),
        ml_public: ml_public.to_vec(),
    };
    let signature = sign_hybrid(&ed_secret, &ml_secret, message).unwrap();
    assert!(verify_hybrid(
        &keys.ed_public,
        &keys.ml_public,
        message,
        &signature
    ));
    (keys, signature)
}

fn verifies(keys: &Keys, message: &[u8], ml_dsa: &[u8]) -> bool {
    ml_dsa_65::verify(&keys.ml_public, message, b"", ml_dsa)
}

#[test]
fn layout_matches_fips_204_ml_dsa_65() {
    // c~ (48) + z (5 polynomials x 256 x 20 bits = 3200) + h (omega + k).
    assert_eq!(
        C_TILDE_BYTES + 5 * 256 * 20 / 8 + OMEGA + K,
        ml_dsa_65::SIGNATURE_BYTES
    );
}

/// Every single-bit change of the 3,373 signature bytes is rejected.
/// About 27,000 ML-DSA-65 verifications: run in release by
/// `.github/workflows/pq-hybrid-signature-non-malleability.yml`.
#[test]
#[ignore = "exhaustive; run with --release -- --ignored"]
fn every_single_bit_flip_of_the_hybrid_signature_is_rejected() {
    let message = b"PulseDAG v3 hybrid non-malleability audit message";
    let (keys, signature) = signed(0x31, message);
    for byte in 0..64 {
        for bit in 0..8 {
            let mut mutated = signature.clone();
            mutated.ed25519[byte] ^= 1 << bit;
            assert!(
                !verify_hybrid(&keys.ed_public, &keys.ml_public, message, &mutated),
                "Ed25519 byte {byte} bit {bit}"
            );
        }
    }
    // ML-DSA-65 alone, so that a rejection cannot come from the Ed25519 check.
    let mut mutated = signature.ml_dsa_65.clone();
    for byte in 0..ml_dsa_65::SIGNATURE_BYTES {
        for bit in 0..8 {
            mutated[byte] ^= 1 << bit;
            assert!(
                !verifies(&keys, message, &mutated),
                "ML-DSA-65 byte {byte} bit {bit}"
            );
            mutated[byte] ^= 1 << bit;
        }
    }
    assert!(verifies(&keys, message, &mutated));
}

/// Hint field: `h[0..omega]` holds the sorted positions of the 1-coefficients,
/// `h[omega + i]` the running count after polynomial `i`.
fn hint_counts(signature: &[u8]) -> Vec<usize> {
    let mut start = 0;
    (0..K)
        .map(|i| {
            let end = usize::from(signature[HINT_OFFSET + OMEGA + i]);
            let count = end - start;
            start = end;
            count
        })
        .collect()
}

/// What a lax decoder would recover: the set of 1-positions per polynomial,
/// ignoring order, repetition and unused slots. A mutation that keeps this
/// set and still fails proves the decoder, not the math, rejected it.
fn lax_hint_sets(signature: &[u8]) -> Vec<std::collections::BTreeSet<u8>> {
    let mut start = 0;
    hint_counts(signature)
        .into_iter()
        .map(|count| {
            let set = signature[HINT_OFFSET + start..HINT_OFFSET + start + count]
                .iter()
                .copied()
                .collect();
            start += count;
            set
        })
        .collect()
}

fn total_hints(signature: &[u8]) -> usize {
    usize::from(signature[HINT_OFFSET + OMEGA + K - 1])
}

/// A signature whose hint field allows the given mutation; deterministic
/// search over messages, so the fixture never depends on randomness.
fn signed_with_hints(need: impl Fn(&[u8]) -> bool) -> (Keys, Vec<u8>, Vec<u8>) {
    (0u32..512)
        .find_map(|n| {
            let message = format!("hint-malleability-{n}").into_bytes();
            let (keys, signature) = signed(0x52, &message);
            need(&signature.ml_dsa_65).then_some((keys, message, signature.ml_dsa_65))
        })
        .expect("a signature with the required hint shape")
}

#[test]
fn hint_positions_must_be_strictly_increasing_within_a_polynomial() {
    let (keys, message, signature) =
        signed_with_hints(|sig| hint_counts(sig).iter().any(|count| *count >= 2));
    let mut start = 0;
    let mut tested = 0;
    for (i, count) in hint_counts(&signature).into_iter().enumerate() {
        let end = start + count;
        for j in start..end.saturating_sub(1) {
            // Same set of positions, other order.
            let mut swapped = signature.clone();
            swapped.swap(HINT_OFFSET + j, HINT_OFFSET + j + 1);
            assert_eq!(lax_hint_sets(&swapped), lax_hint_sets(&signature));
            assert!(!verifies(&keys, &message, &swapped), "poly {i} swap {j}");
            // Repeated position (a set of one fewer element, encoded twice).
            let mut repeated = signature.clone();
            repeated[HINT_OFFSET + j + 1] = repeated[HINT_OFFSET + j];
            assert!(!verifies(&keys, &message, &repeated), "poly {i} repeat {j}");
            tested += 1;
        }
        start = end;
    }
    assert!(tested > 0);
}

#[test]
fn unused_hint_slots_must_be_zero() {
    let (keys, message, signature) = signed_with_hints(|sig| total_hints(sig) < OMEGA);
    for slot in total_hints(&signature)..OMEGA {
        for value in [1u8, 0x80, 0xff] {
            let mut padded = signature.clone();
            padded[HINT_OFFSET + slot] = value;
            assert_eq!(lax_hint_sets(&padded), lax_hint_sets(&signature));
            assert!(
                !verifies(&keys, &message, &padded),
                "slot {slot} value {value}"
            );
        }
    }
}

#[test]
fn hint_counts_must_be_monotonic_and_bounded() {
    let (keys, message, signature) = signed_with_hints(|_| true);
    for i in 0..K {
        for value in [0u8, (OMEGA + 1) as u8, 0xff] {
            let mut bad = signature.clone();
            bad[HINT_OFFSET + OMEGA + i] = value;
            if bad == signature {
                continue;
            }
            assert!(!verifies(&keys, &message, &bad), "count {i} value {value}");
        }
    }
}

#[test]
fn moving_a_hint_between_adjacent_polynomials_is_rejected() {
    // Shifting a count boundary by one reassigns one position to the
    // neighbouring polynomial: a different hint vector, so it must fail.
    let (keys, message, signature) =
        signed_with_hints(|sig| hint_counts(sig).iter().any(|count| *count >= 1));
    let mut tested = 0;
    for i in 0..K - 1 {
        for delta in [-1i16, 1] {
            let slot = HINT_OFFSET + OMEGA + i;
            let value = i16::from(signature[slot]) + delta;
            if !(0..=OMEGA as i16).contains(&value) {
                continue;
            }
            let mut moved = signature.clone();
            moved[slot] = value as u8;
            assert!(
                !verifies(&keys, &message, &moved),
                "boundary {i} delta {delta}"
            );
            tested += 1;
        }
    }
    assert!(tested > 0);
}

/// Different keys and messages: no single-bit change of the challenge seed,
/// the response or the hint verifies (sampled positions per region).
#[test]
fn sampled_bit_flips_reject_across_keys_and_messages() {
    let regions = [
        0..C_TILDE_BYTES,
        C_TILDE_BYTES..HINT_OFFSET,
        HINT_OFFSET..ml_dsa_65::SIGNATURE_BYTES,
    ];
    for seed in 1u8..=8 {
        let message = vec![seed; usize::from(seed) * 37];
        let (keys, signature) = signed(seed, &message);
        for region in regions.clone() {
            for k in 0..16 {
                let byte = region.start + (k * 131 + usize::from(seed) * 17) % region.len();
                let mut mutated = signature.ml_dsa_65.clone();
                mutated[byte] ^= 1 << (k % 8);
                assert!(
                    !verifies(&keys, &message, &mutated),
                    "seed {seed} byte {byte}"
                );
            }
        }
    }
}

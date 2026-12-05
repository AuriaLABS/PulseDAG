//! Hybrid Ed25519 AND ML-DSA-65 authorization primitive (PQ-03).
//!
//! Both signatures must verify over the *same* message bytes, and the caller supplies
//! those bytes already bound to the chain identity. Acceptance requires **both** components:
//! an OR rule would let an attacker downgrade to the weaker, classical signature.
//!
//! Domain separation (PQ-04 decision D1, #1601): ML-DSA-65 uses the pure external
//! interface with an **empty FIPS 204 context**, and the domain lives inside the
//! message. Callers must pass bytes that start with a length-prefixed PulseDAG v3
//! domain tag, such as `signing_message_v3`. An empty context keeps backends that
//! expose no context parameter (aws-lc-rs) interchangeable with fips204.
//!
//! This module is a pure primitive. It is not wired into consensus, transaction
//! admission or wallets, and it does not define the canonical message encoding (PQ-04).

use ed25519_dalek::{Signature as Ed25519Signature, Signer, SigningKey, VerifyingKey};

use crate::ml_dsa_65;

/// FIPS 204 context for hybrid authorization: empty by design (PQ-04 D1).
pub const HYBRID_AUTH_FIPS_CONTEXT: &[u8] = b"";

/// A hybrid signature: one Ed25519 signature and one ML-DSA-65 signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HybridAuthSignature {
    pub ed25519: [u8; 64],
    pub ml_dsa_65: Vec<u8>,
}

/// Signs `message` with both keys. The ML-DSA signature is deterministic (zero `rnd`).
pub fn sign_hybrid(
    ed25519_secret: &[u8; 32],
    ml_dsa_65_secret: &[u8],
    message: &[u8],
) -> Result<HybridAuthSignature, ml_dsa_65::MlDsa65Error> {
    let ed = SigningKey::from_bytes(ed25519_secret)
        .sign(message)
        .to_bytes();
    let pq = ml_dsa_65::sign_with_rnd(
        ml_dsa_65_secret,
        &[0u8; 32],
        message,
        HYBRID_AUTH_FIPS_CONTEXT,
    )?;
    Ok(HybridAuthSignature {
        ed25519: ed,
        ml_dsa_65: pq.to_vec(),
    })
}

/// Returns `true` only if **both** the Ed25519 and the ML-DSA-65 signatures verify.
pub fn verify_hybrid(
    ed25519_public: &[u8; 32],
    ml_dsa_65_public: &[u8],
    message: &[u8],
    signature: &HybridAuthSignature,
) -> bool {
    let Ok(vk) = VerifyingKey::from_bytes(ed25519_public) else {
        return false;
    };
    // `verify_strict` rejects weak (small-order) public keys and small-order R. Plain
    // `verify` accepts a trivial forgery under the identity key, which would reduce
    // this AND rule to ML-DSA-only authorization.
    //
    // Order (PQ-04 D6): the cheap Ed25519 check runs first and a failure skips the
    // ~10x costlier ML-DSA-65 verification, bounding work on invalid signatures.
    // All inputs are public, so early exit leaks nothing secret. No constant-time
    // guarantee is made.
    if vk
        .verify_strict(message, &Ed25519Signature::from_bytes(&signature.ed25519))
        .is_err()
    {
        return false;
    }
    ml_dsa_65::verify(
        ml_dsa_65_public,
        message,
        HYBRID_AUTH_FIPS_CONTEXT,
        &signature.ml_dsa_65,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ED_SECRET: [u8; 32] = [11u8; 32];
    const PQ_SEED: [u8; 32] = [23u8; 32];
    const MSG: &[u8] = b"chain-bound canonical message (test)";

    fn keys() -> ([u8; 32], [u8; 32], Vec<u8>, Vec<u8>) {
        let ed_pub = SigningKey::from_bytes(&ED_SECRET)
            .verifying_key()
            .to_bytes();
        let (pq_pub, pq_sec) = ml_dsa_65::keygen_from_seed(&PQ_SEED);
        (ED_SECRET, ed_pub, pq_sec.to_vec(), pq_pub.to_vec())
    }

    #[test]
    fn valid_hybrid_signature_is_accepted() {
        let (ed_sec, ed_pub, pq_sec, pq_pub) = keys();
        let sig = sign_hybrid(&ed_sec, &pq_sec, MSG).unwrap();
        assert!(verify_hybrid(&ed_pub, &pq_pub, MSG, &sig));
    }

    #[test]
    fn classical_only_signature_is_rejected_no_downgrade() {
        // An attacker holding a valid Ed25519 signature but no ML-DSA signature must fail.
        let (ed_sec, ed_pub, _pq_sec, pq_pub) = keys();
        let good = sign_hybrid(&ed_sec, &ml_dsa_65::keygen_from_seed(&[9u8; 32]).1, MSG).unwrap();
        let ed_only = HybridAuthSignature {
            ed25519: good.ed25519,
            ml_dsa_65: vec![0u8; ml_dsa_65::SIGNATURE_BYTES],
        };
        assert!(!verify_hybrid(&ed_pub, &pq_pub, MSG, &ed_only));
    }

    #[test]
    fn pq_only_signature_is_rejected() {
        let (ed_sec, ed_pub, pq_sec, pq_pub) = keys();
        let good = sign_hybrid(&ed_sec, &pq_sec, MSG).unwrap();
        let bad_ed = HybridAuthSignature {
            ed25519: [0u8; 64],
            ml_dsa_65: good.ml_dsa_65.clone(),
        };
        assert!(!verify_hybrid(&ed_pub, &pq_pub, MSG, &bad_ed));
    }

    #[test]
    fn different_message_or_chain_binding_is_rejected() {
        let (ed_sec, ed_pub, pq_sec, pq_pub) = keys();
        let sig = sign_hybrid(&ed_sec, &pq_sec, MSG).unwrap();
        assert!(!verify_hybrid(
            &ed_pub,
            &pq_pub,
            b"same tx, other chain",
            &sig
        ));
        // Same message under a different chain prefix must not verify (replay across chains).
        let mut other_chain = b"chain-B|".to_vec();
        other_chain.extend_from_slice(MSG);
        assert!(!verify_hybrid(&ed_pub, &pq_pub, &other_chain, &sig));
    }

    #[test]
    fn weak_ed25519_key_forgery_cannot_ride_on_a_valid_pq_signature() {
        use ed25519_dalek::Verifier;
        // Identity point as public key; R = identity, S = 0. This verifies under
        // non-strict Ed25519 for any message, without knowing any secret.
        let mut weak_pk = [0u8; 32];
        weak_pk[0] = 1;
        let mut forged = [0u8; 64];
        forged[0] = 1;
        let vk = VerifyingKey::from_bytes(&weak_pk).expect("identity decodes");
        assert!(
            vk.verify(MSG, &Ed25519Signature::from_bytes(&forged))
                .is_ok(),
            "precondition: plain verify accepts the forgery, so this test exercises the bypass"
        );

        let (_, _, pq_sec, pq_pub) = keys();
        let pq_sig =
            ml_dsa_65::sign_with_rnd(&pq_sec, &[0u8; 32], MSG, HYBRID_AUTH_FIPS_CONTEXT).unwrap();
        let sig = HybridAuthSignature {
            ed25519: forged,
            ml_dsa_65: pq_sig.to_vec(),
        };
        assert!(!verify_hybrid(&weak_pk, &pq_pub, MSG, &sig));
    }

    #[test]
    fn ml_dsa_signature_under_a_non_empty_context_is_rejected() {
        // D1: only the empty FIPS context authorizes. A signature produced under any
        // other context (for example a former fixed context) must not verify.
        let (ed_sec, ed_pub, pq_sec, pq_pub) = keys();
        let good = sign_hybrid(&ed_sec, &pq_sec, MSG).unwrap();
        assert!(verify_hybrid(&ed_pub, &pq_pub, MSG, &good));
        let other_ctx =
            ml_dsa_65::sign_with_rnd(&pq_sec, &[0u8; 32], MSG, b"PulseDAG:hybrid-auth:v1").unwrap();
        let sig = HybridAuthSignature {
            ed25519: good.ed25519,
            ml_dsa_65: other_ctx.to_vec(),
        };
        assert!(!verify_hybrid(&ed_pub, &pq_pub, MSG, &sig));
    }

    #[test]
    fn hybrid_ml_dsa_component_matches_plain_empty_context_signature() {
        // The hybrid ML-DSA component is exactly a pure ML-DSA-65 signature with an
        // empty context, so any FIPS 204 backend without context support can verify it.
        let (ed_sec, _, pq_sec, pq_pub) = keys();
        let sig = sign_hybrid(&ed_sec, &pq_sec, MSG).unwrap();
        assert!(ml_dsa_65::verify(&pq_pub, MSG, b"", &sig.ml_dsa_65));
    }

    #[test]
    fn malformed_public_keys_are_rejected_without_panic() {
        let (ed_sec, ed_pub, pq_sec, pq_pub) = keys();
        let sig = sign_hybrid(&ed_sec, &pq_sec, MSG).unwrap();
        assert!(!verify_hybrid(&ed_pub, &pq_pub[..10], MSG, &sig));
        // A valid signature must not verify under an unrelated Ed25519 key.
        assert!(!verify_hybrid(&[0u8; 32], &pq_pub, MSG, &sig));
    }
}

//! Signer side of hybrid v3 transaction authorization (PQ-05 W3, #1601).
//!
//! Produces the `pqc1` signature envelope for one input over the genesis-bound
//! `signing_message_v3`. Verification lives in `pulsedag-core`
//! (`verify_transaction_authorization_v3`); this module only signs, so the OS
//! random number generator stays out of consensus code.
//!
//! - ML-DSA-65 is **hedged**: 32 fresh bytes from the OS RNG per signature, wiped
//!   after use. If the RNG fails, no signature is produced.
//! - Ed25519 is RFC 8032 (deterministic).
//! - Every signature is verified with the consensus verifier before it is returned
//!   (sign-then-verify), which catches a secret key that does not match the input's
//!   public key and faulty signing.

use ed25519_dalek::{Signer, SigningKey};
use pulsedag_core::hybrid_authorization::{
    verify_hybrid, HybridAuthSignature, HYBRID_AUTH_FIPS_CONTEXT,
};
use pulsedag_core::{
    decode_hybrid_public_key_v1, encode_hybrid_signature_v1, errors::PulseError, ml_dsa_65,
    signing_message_v3, types::Transaction, ChainBindingV3,
};
use rand::rand_core::TryRng;
use zeroize::Zeroizing;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TxSigningV3Error {
    InputIndexOutOfRange {
        index: usize,
        inputs: usize,
    },
    /// Transaction bytes or envelopes are not valid v3 (message from `pulsedag-core`).
    Encoding(String),
    /// The Ed25519 secret key does not match the input's public key.
    Ed25519KeyMismatch,
    /// The produced signature did not verify against the input's public key
    /// (wrong ML-DSA-65 secret key or a signing fault). Nothing is returned.
    SelfCheckFailed,
    /// The OS random number generator failed; hedged ML-DSA signing is refused.
    RandomnessUnavailable,
    MlDsa(ml_dsa_65::MlDsa65Error),
}

impl std::fmt::Display for TxSigningV3Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InputIndexOutOfRange { index, inputs } => {
                write!(f, "input {index} out of range ({inputs} inputs)")
            }
            Self::Encoding(e) => write!(f, "invalid v3 transaction: {e}"),
            Self::Ed25519KeyMismatch => write!(f, "Ed25519 secret key does not match the input"),
            Self::SelfCheckFailed => write!(f, "hybrid signature failed its self-check"),
            Self::RandomnessUnavailable => write!(f, "OS randomness unavailable"),
            Self::MlDsa(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for TxSigningV3Error {}

fn encoding_error(error: PulseError) -> TxSigningV3Error {
    TxSigningV3Error::Encoding(error.to_string())
}

/// Signs input `index` of a v3 transaction and returns its `pqc1` signature envelope.
///
/// The caller places the result in `tx.inputs[index].signature`. Signing order does
/// not matter: the signed message excludes every input's signature.
pub fn sign_transaction_input_v3(
    tx: &Transaction,
    binding: &ChainBindingV3,
    index: usize,
    ed25519_secret: &[u8; 32],
    ml_dsa_65_secret: &[u8],
) -> Result<String, TxSigningV3Error> {
    sign_with_randomness(
        tx,
        binding,
        index,
        ed25519_secret,
        ml_dsa_65_secret,
        |rnd| rand::rngs::SysRng.try_fill_bytes(rnd).map_err(|_| ()),
    )
}

fn sign_with_randomness(
    tx: &Transaction,
    binding: &ChainBindingV3,
    index: usize,
    ed25519_secret: &[u8; 32],
    ml_dsa_65_secret: &[u8],
    fill_randomness: impl FnOnce(&mut [u8; 32]) -> Result<(), ()>,
) -> Result<String, TxSigningV3Error> {
    let input = tx
        .inputs
        .get(index)
        .ok_or(TxSigningV3Error::InputIndexOutOfRange {
            index,
            inputs: tx.inputs.len(),
        })?;
    let message = signing_message_v3(tx, binding).map_err(encoding_error)?;
    sign_message_with_randomness(
        &message,
        &input.public_key,
        ed25519_secret,
        ml_dsa_65_secret,
        fill_randomness,
    )
}

/// Shared hybrid signer core: checks the Ed25519 key against `public_key_envelope`,
/// signs `message` (hedged ML-DSA-65, RFC 8032 Ed25519, empty FIPS context), verifies
/// the result with the consensus verifier and returns the `pqc1` signature envelope.
///
/// Crate-private: callers must supply bytes that already start with a
/// length-prefixed PulseDAG domain (`signing_message_v3` or
/// `hybrid_message_signing::hybrid_domain_message_v1`).
pub(crate) fn sign_message_with_randomness(
    message: &[u8],
    public_key_envelope: &str,
    ed25519_secret: &[u8; 32],
    ml_dsa_65_secret: &[u8],
    fill_randomness: impl FnOnce(&mut [u8; 32]) -> Result<(), ()>,
) -> Result<String, TxSigningV3Error> {
    let keys = decode_hybrid_public_key_v1(public_key_envelope).map_err(encoding_error)?;

    let ed_signing = SigningKey::from_bytes(ed25519_secret);
    let ed_public = ed_signing.verifying_key().to_bytes();
    if keys.ed25519.as_slice() != ed_public.as_slice() {
        return Err(TxSigningV3Error::Ed25519KeyMismatch);
    }

    let mut rnd = Zeroizing::new([0u8; 32]);
    fill_randomness(&mut rnd).map_err(|()| TxSigningV3Error::RandomnessUnavailable)?;
    let ml_signature =
        ml_dsa_65::sign_with_rnd(ml_dsa_65_secret, &rnd, message, HYBRID_AUTH_FIPS_CONTEXT)
            .map_err(TxSigningV3Error::MlDsa)?;
    let ed_signature = ed_signing.sign(message).to_bytes();

    let hybrid = HybridAuthSignature {
        ed25519: ed_signature,
        ml_dsa_65: ml_signature.to_vec(),
    };
    if !verify_hybrid(&ed_public, &keys.ml_dsa_65, message, &hybrid) {
        return Err(TxSigningV3Error::SelfCheckFailed);
    }
    encode_hybrid_signature_v1(&ed_signature, &ml_signature).map_err(encoding_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulsedag_core::{
        compute_txid_v3, compute_wtxid_v3, encode_hybrid_public_key_v1,
        types::{OutPoint, TxInput, TxOutput},
        verify_transaction_authorization_v3, TRANSACTION_VERSION_V3,
    };

    struct Keys {
        ed: [u8; 32],
        ml: Box<[u8; ml_dsa_65::SECRET_KEY_BYTES]>,
        public: String,
    }

    fn keys(seed: u8) -> Keys {
        let ed = [seed; 32];
        let ed_public = SigningKey::from_bytes(&ed).verifying_key().to_bytes();
        let (ml_public, ml) = ml_dsa_65::keygen_from_seed(&[seed.wrapping_add(1); 32]);
        Keys {
            ed,
            ml: Box::new(ml),
            public: encode_hybrid_public_key_v1(&ed_public, &ml_public).unwrap(),
        }
    }

    fn binding() -> ChainBindingV3 {
        ChainBindingV3::new("pulsedag-testnet-v3", [0xab; 32]).unwrap()
    }

    fn tx(a: &Keys, b: &Keys) -> Transaction {
        let input = |byte: &str, public: &str| TxInput {
            previous_output: OutPoint {
                txid: byte.repeat(32),
                index: 0,
            },
            public_key: public.to_string(),
            signature: String::new(),
        };
        Transaction {
            txid: String::new(),
            version: TRANSACTION_VERSION_V3,
            inputs: vec![input("aa", &a.public), input("bb", &b.public)],
            outputs: vec![TxOutput {
                address: pulsedag_core::pq_address_from_commitment_v1(&[0x5a; 32]),
                amount: 500,
            }],
            fee: 5,
            nonce: 1,
        }
    }

    fn sign_all(tx: &mut Transaction, signers: &[&Keys]) {
        for (i, k) in signers.iter().enumerate() {
            tx.inputs[i].signature =
                sign_transaction_input_v3(tx, &binding(), i, &k.ed, &k.ml[..]).unwrap();
        }
    }

    #[test]
    fn signed_transaction_passes_consensus_verification() {
        let (a, b) = (keys(3), keys(9));
        let mut t = tx(&a, &b);
        sign_all(&mut t, &[&a, &b]);
        verify_transaction_authorization_v3(&t, &binding()).unwrap();
    }

    #[test]
    fn signing_order_does_not_matter() {
        let (a, b) = (keys(3), keys(9));
        let mut t = tx(&a, &b);
        t.inputs[1].signature =
            sign_transaction_input_v3(&t, &binding(), 1, &b.ed, &b.ml[..]).unwrap();
        t.inputs[0].signature =
            sign_transaction_input_v3(&t, &binding(), 0, &a.ed, &a.ml[..]).unwrap();
        verify_transaction_authorization_v3(&t, &binding()).unwrap();
    }

    #[test]
    fn hedged_resigning_keeps_txid_and_changes_wtxid() {
        // End-to-end check of PQ-04 D4 with real randomized ML-DSA signatures.
        let (a, b) = (keys(3), keys(9));
        let mut first = tx(&a, &b);
        sign_all(&mut first, &[&a, &b]);
        let mut second = tx(&a, &b);
        sign_all(&mut second, &[&a, &b]);

        assert_ne!(first.inputs[0].signature, second.inputs[0].signature);
        verify_transaction_authorization_v3(&second, &binding()).unwrap();
        assert_eq!(
            compute_txid_v3(&first, &binding()).unwrap(),
            compute_txid_v3(&second, &binding()).unwrap()
        );
        assert_ne!(
            compute_wtxid_v3(&first, &binding()).unwrap(),
            compute_wtxid_v3(&second, &binding()).unwrap()
        );
    }

    #[test]
    fn randomness_failure_refuses_to_sign() {
        let (a, b) = (keys(3), keys(9));
        let t = tx(&a, &b);
        assert_eq!(
            sign_with_randomness(&t, &binding(), 0, &a.ed, &a.ml[..], |_| Err(())),
            Err(TxSigningV3Error::RandomnessUnavailable)
        );
    }

    #[test]
    fn fixed_randomness_is_reproducible() {
        let (a, b) = (keys(3), keys(9));
        let t = tx(&a, &b);
        let fixed = |rnd: &mut [u8; 32]| {
            *rnd = [7u8; 32];
            Ok(())
        };
        let x = sign_with_randomness(&t, &binding(), 0, &a.ed, &a.ml[..], fixed).unwrap();
        let y = sign_with_randomness(&t, &binding(), 0, &a.ed, &a.ml[..], fixed).unwrap();
        assert_eq!(x, y);
    }

    #[test]
    fn wrong_keys_and_index_are_refused() {
        let (a, b) = (keys(3), keys(9));
        let t = tx(&a, &b);
        assert_eq!(
            sign_transaction_input_v3(&t, &binding(), 2, &a.ed, &a.ml[..]),
            Err(TxSigningV3Error::InputIndexOutOfRange {
                index: 2,
                inputs: 2
            })
        );
        // Ed25519 key of another input: refused before any signing.
        assert_eq!(
            sign_transaction_input_v3(&t, &binding(), 0, &b.ed, &a.ml[..]),
            Err(TxSigningV3Error::Ed25519KeyMismatch)
        );
        // Right Ed25519 key, wrong ML-DSA key: caught by the self-check.
        assert_eq!(
            sign_transaction_input_v3(&t, &binding(), 0, &a.ed, &b.ml[..]),
            Err(TxSigningV3Error::SelfCheckFailed)
        );
    }

    #[test]
    fn signature_for_one_chain_fails_on_another() {
        let (a, b) = (keys(3), keys(9));
        let mut t = tx(&a, &b);
        sign_all(&mut t, &[&a, &b]);
        let other = ChainBindingV3::new("pulsedag-testnet-v3", [0xcd; 32]).unwrap();
        assert!(verify_transaction_authorization_v3(&t, &other).is_err());
    }
}

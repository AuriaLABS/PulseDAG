//! FIPS 204 ML-DSA-65 wrappers (PQ-02).
//!
//! This module adapts the pinned `fips204` implementation to PulseDAG's byte-oriented
//! interfaces. It deliberately contains no signature arithmetic of its own.
//!
//! Scope of this slice:
//! - key generation from a 32-byte seed (ACVP keyGen);
//! - the *pure external* interface with an explicit context of at most 255 bytes;
//! - signing with an explicit 32-byte `rnd` (all zeros = deterministic, FIPS 204 Alg. 2).
//!
//! Not in this slice: HashML-DSA (pre-hash), the internal interface, OS-RNG signing,
//! hybrid Ed25519 + ML-DSA authorization (PQ-03) and private-key storage (PQ-05).
//! Verification returns `false` on any malformed input and never panics.
//!
//! Secret-key handling: the wrapper wipes its own copy of the secret key, and the
//! parsed `fips204` private key is zeroized on drop. Rust cannot guarantee that
//! by-value copies made across the dependency boundary or by the compiler are erased,
//! and `keygen_from_seed` returns the secret key to the caller, who owns wiping it.
//! The wallet/keystore boundary (PQ-05) must be reviewed before handling real keys.

use fips204::ml_dsa_65;
use fips204::traits::{KeyGen, SerDes, Signer, Verifier};
use zeroize::Zeroizing;

/// FIPS 204 ML-DSA-65 public key length in bytes.
pub const PUBLIC_KEY_BYTES: usize = 1_952;
/// FIPS 204 ML-DSA-65 secret key length in bytes.
pub const SECRET_KEY_BYTES: usize = 4_032;
/// FIPS 204 ML-DSA-65 signature length in bytes.
pub const SIGNATURE_BYTES: usize = 3_309;
/// Maximum context length accepted by FIPS 204 for the pure interface.
pub const MAX_CONTEXT_BYTES: usize = 255;

/// Errors from the ML-DSA-65 wrappers. Verification does not use this type; it returns `bool`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MlDsa65Error {
    /// Context exceeds [`MAX_CONTEXT_BYTES`].
    ContextTooLong { len: usize },
    /// A key or signature byte slice has the wrong length.
    InvalidLength {
        what: &'static str,
        expected: usize,
        actual: usize,
    },
    /// The underlying implementation rejected the key bytes.
    InvalidKey(&'static str),
    /// The underlying implementation failed to sign.
    SigningFailed(&'static str),
}

impl std::fmt::Display for MlDsa65Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ContextTooLong { len } => {
                write!(
                    f,
                    "ML-DSA-65 context is {len} bytes, maximum is {MAX_CONTEXT_BYTES}"
                )
            }
            Self::InvalidLength {
                what,
                expected,
                actual,
            } => {
                write!(f, "ML-DSA-65 {what} is {actual} bytes, expected {expected}")
            }
            Self::InvalidKey(msg) => write!(f, "invalid ML-DSA-65 key: {msg}"),
            Self::SigningFailed(msg) => write!(f, "ML-DSA-65 signing failed: {msg}"),
        }
    }
}

impl std::error::Error for MlDsa65Error {}

/// Generates `(public_key, secret_key)` from a 32-byte seed, as in FIPS 204 `ML-DSA.KeyGen_internal`.
pub fn keygen_from_seed(seed: &[u8; 32]) -> ([u8; PUBLIC_KEY_BYTES], [u8; SECRET_KEY_BYTES]) {
    let (pk, sk) = ml_dsa_65::KG::keygen_from_seed(seed);
    (pk.into_bytes(), sk.into_bytes())
}

/// Signs `message` under `ctx` with the pure external interface.
///
/// `rnd` is the 32-byte per-signature randomness. Pass `[0u8; 32]` for deterministic signing.
pub fn sign_with_rnd(
    secret_key: &[u8],
    rnd: &[u8; 32],
    message: &[u8],
    ctx: &[u8],
) -> Result<[u8; SIGNATURE_BYTES], MlDsa65Error> {
    if ctx.len() > MAX_CONTEXT_BYTES {
        return Err(MlDsa65Error::ContextTooLong { len: ctx.len() });
    }
    // The wrapper-owned copy is wiped on drop, including on error paths.
    // `try_from_bytes` takes the array by value; that argument copy belongs to the
    // dependency boundary and is not covered here (see module docs).
    let sk_bytes = Zeroizing::new(to_array::<SECRET_KEY_BYTES>("secret key", secret_key)?);
    let sk = ml_dsa_65::PrivateKey::try_from_bytes(*sk_bytes).map_err(MlDsa65Error::InvalidKey)?;
    sk.try_sign_with_seed(rnd, message, ctx)
        .map_err(MlDsa65Error::SigningFailed)
}

/// Verifies a pure external ML-DSA-65 signature.
///
/// Returns `false` for wrong lengths, an over-long context, a malformed key, or an invalid signature.
pub fn verify(public_key: &[u8], message: &[u8], ctx: &[u8], signature: &[u8]) -> bool {
    if ctx.len() > MAX_CONTEXT_BYTES {
        return false;
    }
    let Ok(pk_bytes) = to_array::<PUBLIC_KEY_BYTES>("public key", public_key) else {
        return false;
    };
    let Ok(sig_bytes) = to_array::<SIGNATURE_BYTES>("signature", signature) else {
        return false;
    };
    let Ok(pk) = ml_dsa_65::PublicKey::try_from_bytes(pk_bytes) else {
        return false;
    };
    pk.verify(message, &sig_bytes, ctx)
}

fn to_array<const N: usize>(what: &'static str, bytes: &[u8]) -> Result<[u8; N], MlDsa65Error> {
    bytes.try_into().map_err(|_| MlDsa65Error::InvalidLength {
        what,
        expected: N,
        actual: bytes.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEED: [u8; 32] = [7u8; 32];
    const MSG: &[u8] = b"pulsedag pq-02 unit message";
    const CTX: &[u8] = b"PulseDAG:test:v1";

    #[test]
    fn size_constants_match_fips204() {
        assert_eq!(PUBLIC_KEY_BYTES, ml_dsa_65::PK_LEN);
        assert_eq!(SECRET_KEY_BYTES, ml_dsa_65::SK_LEN);
        assert_eq!(SIGNATURE_BYTES, ml_dsa_65::SIG_LEN);
    }

    #[test]
    fn sign_then_verify_round_trip() {
        let (pk, sk) = keygen_from_seed(&SEED);
        let sig = sign_with_rnd(&sk, &[0u8; 32], MSG, CTX).expect("sign");
        assert!(verify(&pk, MSG, CTX, &sig));
    }

    #[test]
    fn deterministic_signing_is_stable() {
        let (_, sk) = keygen_from_seed(&SEED);
        let a = sign_with_rnd(&sk, &[0u8; 32], MSG, CTX).unwrap();
        let b = sign_with_rnd(&sk, &[0u8; 32], MSG, CTX).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn tampered_message_context_or_signature_is_rejected() {
        let (pk, sk) = keygen_from_seed(&SEED);
        let sig = sign_with_rnd(&sk, &[0u8; 32], MSG, CTX).unwrap();
        assert!(!verify(&pk, b"other message", CTX, &sig));
        assert!(!verify(&pk, MSG, b"other context", &sig));
        let mut bad = sig;
        bad[SIGNATURE_BYTES / 2] ^= 0x01;
        assert!(!verify(&pk, MSG, CTX, &bad));
    }

    #[test]
    fn wrong_lengths_are_rejected_without_panic() {
        let (pk, sk) = keygen_from_seed(&SEED);
        let sig = sign_with_rnd(&sk, &[0u8; 32], MSG, CTX).unwrap();
        assert!(!verify(&pk[..PUBLIC_KEY_BYTES - 1], MSG, CTX, &sig));
        assert!(!verify(&pk, MSG, CTX, &sig[..SIGNATURE_BYTES - 1]));
        assert!(!verify(&[], MSG, CTX, &[]));
        assert!(matches!(
            sign_with_rnd(&sk[..10], &[0u8; 32], MSG, CTX),
            Err(MlDsa65Error::InvalidLength {
                what: "secret key",
                ..
            })
        ));
    }

    #[test]
    fn context_longer_than_255_bytes_is_rejected() {
        let (pk, sk) = keygen_from_seed(&SEED);
        let long = vec![0u8; MAX_CONTEXT_BYTES + 1];
        assert_eq!(
            sign_with_rnd(&sk, &[0u8; 32], MSG, &long),
            Err(MlDsa65Error::ContextTooLong { len: 256 })
        );
        let sig = sign_with_rnd(&sk, &[0u8; 32], MSG, &vec![0u8; MAX_CONTEXT_BYTES]).unwrap();
        assert!(!verify(&pk, MSG, &long, &sig));
    }
}

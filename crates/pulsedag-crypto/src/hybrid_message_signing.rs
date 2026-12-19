//! Domain-separated hybrid signatures over non-transaction messages (PQ-05 W5, #1601).
//!
//! The hybrid key signs transactions through `tx_signing_v3`. A few wallet records
//! (today only the backup verification receipt v2) also need a hybrid signature.
//! They go through this module, which keeps the PQ-04 D1 key-usage rule:
//!
//! - the domain is a **closed enum**, never caller-supplied bytes, so this API can
//!   neither sign arbitrary bytes nor produce a transaction or reward signature;
//! - the signed message is `u32 BE len(domain) || domain || payload`. Every v3
//!   transaction signature message (PQ-04 D9) starts with
//!   `u32 LE 32 || "PulseDAG:tx-sig:v3:bin1:sha3-512"`, so the first four bytes
//!   alone separate the two families (`tests/hybrid_domain_separation.rs`);
//! - signing reuses the transaction signer core: hedged ML-DSA-65 with fresh OS
//!   randomness (refused if the RNG fails), RFC 8032 Ed25519, empty FIPS context
//!   and sign-then-verify against the stated public-key envelope.

use pulsedag_core::{
    decode_hybrid_public_key_v1, decode_hybrid_signature_v1,
    hybrid_authorization::{verify_hybrid, HybridAuthSignature},
};
use rand::rand_core::TryRng;

use crate::tx_signing_v3::{sign_message_with_randomness, TxSigningV3Error};

/// Non-transaction purposes a hybrid wallet key may sign. Adding a variant is a
/// reviewed protocol change: its tag must not collide with any other PulseDAG domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HybridMessageDomainV1 {
    /// Wallet backup verification receipt v2 (PQ-05 W5).
    WalletBackupVerificationV2,
}

impl HybridMessageDomainV1 {
    pub const fn tag(self) -> &'static [u8] {
        match self {
            Self::WalletBackupVerificationV2 => b"PulseDAG:wallet-backup-verification:v2",
        }
    }
}

/// The exact bytes both hybrid components sign for `domain` and `payload`.
pub fn hybrid_domain_message_v1(domain: HybridMessageDomainV1, payload: &[u8]) -> Vec<u8> {
    let tag = domain.tag();
    let mut message = Vec::with_capacity(4 + tag.len() + payload.len());
    // Tags are short compile-time constants, so the cast cannot truncate.
    message.extend_from_slice(&(tag.len() as u32).to_be_bytes());
    message.extend_from_slice(tag);
    message.extend_from_slice(payload);
    message
}

/// Signs `payload` under `domain` with the key behind `public_key_envelope` and
/// returns the `pqc1` signature envelope.
pub fn sign_domain_message_hybrid_v1(
    domain: HybridMessageDomainV1,
    payload: &[u8],
    public_key_envelope: &str,
    ed25519_secret: &[u8; 32],
    ml_dsa_65_secret: &[u8],
) -> Result<String, TxSigningV3Error> {
    sign_message_with_randomness(
        &hybrid_domain_message_v1(domain, payload),
        public_key_envelope,
        ed25519_secret,
        ml_dsa_65_secret,
        |rnd| rand::rngs::SysRng.try_fill_bytes(rnd).map_err(|_| ()),
    )
}

/// `true` only if both components of `signature_envelope` verify over the domain
/// message (Ed25519 `verify_strict` AND ML-DSA-65). Malformed input is `false`.
pub fn verify_domain_message_hybrid_v1(
    domain: HybridMessageDomainV1,
    payload: &[u8],
    public_key_envelope: &str,
    signature_envelope: &str,
) -> bool {
    let (Ok(keys), Ok(signature)) = (
        decode_hybrid_public_key_v1(public_key_envelope),
        decode_hybrid_signature_v1(signature_envelope),
    ) else {
        return false;
    };
    let (Ok(ed25519_public), Ok(ed25519_signature)) = (
        <[u8; 32]>::try_from(keys.ed25519.as_slice()),
        <[u8; 64]>::try_from(signature.ed25519.as_slice()),
    ) else {
        return false;
    };
    verify_hybrid(
        &ed25519_public,
        &keys.ml_dsa_65,
        &hybrid_domain_message_v1(domain, payload),
        &HybridAuthSignature {
            ed25519: ed25519_signature,
            ml_dsa_65: signature.ml_dsa_65.to_vec(),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ml_dsa_65;
    use ed25519_dalek::SigningKey;
    use pulsedag_core::encode_hybrid_public_key_v1;

    const DOMAIN: HybridMessageDomainV1 = HybridMessageDomainV1::WalletBackupVerificationV2;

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

    #[test]
    fn message_framing_is_big_endian_length_and_tag() {
        let message = hybrid_domain_message_v1(DOMAIN, b"payload");
        assert_eq!(&message[..4], &38u32.to_be_bytes());
        assert_eq!(&message[4..42], b"PulseDAG:wallet-backup-verification:v2");
        assert_eq!(&message[42..], b"payload");
    }

    fn d8_transaction(k: &Keys) -> pulsedag_core::types::Transaction {
        use pulsedag_core::types::{OutPoint, Transaction, TxInput, TxOutput};
        Transaction {
            txid: String::new(),
            version: pulsedag_core::TRANSACTION_VERSION_V3,
            inputs: vec![TxInput {
                previous_output: OutPoint {
                    txid: "ab".repeat(32),
                    index: 0,
                },
                public_key: k.public.clone(),
                signature: String::new(),
            }],
            outputs: vec![TxOutput {
                address: pulsedag_core::pq_address_from_commitment_v1(&[0x5a; 32]),
                amount: 1,
            }],
            fee: 1,
            nonce: 1,
        }
    }

    #[test]
    fn domain_messages_cannot_be_transaction_or_reward_messages() {
        // Compare against the real messages on main, not a remembered prefix: the
        // D9 signed message and the bin1 identity preimage it digests.
        let k = keys(5);
        let binding =
            pulsedag_core::ChainBindingV3::new("pulsedag-testnet-v3", [0xab; 32]).unwrap();
        let tx = d8_transaction(&k);
        let tx_message = pulsedag_core::signing_message_v3(&tx, &binding).unwrap();
        let preimage = pulsedag_core::tx_v3_bin::signing_message_v3_bin(&tx, &binding).unwrap();
        let message = hybrid_domain_message_v1(DOMAIN, &[]);
        assert_ne!(message[..4], tx_message[..4]);
        assert_ne!(message[..4], preimage[..4]);
        assert!(!tx_message.starts_with(&message));
        assert!(!DOMAIN.tag().starts_with(b"PulseDAG:unsigned-tx"));
        assert!(!DOMAIN.tag().starts_with(b"PulseDAG:reward-claim"));
    }

    #[test]
    fn receipt_signature_never_authorizes_a_transaction() {
        // Cross-protocol: a receipt signature over the exact tx message bytes as
        // payload still signs a different message, so it cannot authorize the tx.
        let k = keys(5);
        let binding =
            pulsedag_core::ChainBindingV3::new("pulsedag-testnet-v3", [0xab; 32]).unwrap();
        let mut tx = d8_transaction(&k);
        let tx_message = pulsedag_core::signing_message_v3(&tx, &binding).unwrap();
        tx.inputs[0].signature =
            sign_domain_message_hybrid_v1(DOMAIN, &tx_message, &k.public, &k.ed, &k.ml[..])
                .unwrap();
        assert!(pulsedag_core::verify_transaction_authorization_v3(&tx, &binding).is_err());
        // And a real transaction signature is not a receipt signature.
        tx.inputs[0].signature =
            crate::tx_signing_v3::sign_transaction_input_v3(&tx, &binding, 0, &k.ed, &k.ml[..])
                .unwrap();
        pulsedag_core::verify_transaction_authorization_v3(&tx, &binding).unwrap();
        // PQ-04 D9: a transaction signature covers the 100-byte D9 message. It is
        // not a receipt signature for any payload an attacker could take from the
        // transaction: the full D9 message, its digest (domain stripped) or the
        // bin1 identity preimage.
        let preimage = pulsedag_core::tx_v3_bin::signing_message_v3_bin(&tx, &binding).unwrap();
        let digest_len = pulsedag_core::tx_v3_bin::TX_SIGNATURE_V3_DOMAIN.len() + 4;
        for payload in [&tx_message[..], &tx_message[digest_len..], &preimage[..]] {
            assert!(!verify_domain_message_hybrid_v1(
                DOMAIN,
                payload,
                &k.public,
                &tx.inputs[0].signature
            ));
        }
    }

    #[test]
    fn sign_and_verify_round_trip_and_reject_tampering() {
        let k = keys(5);
        let signature =
            sign_domain_message_hybrid_v1(DOMAIN, b"receipt", &k.public, &k.ed, &k.ml[..]).unwrap();
        assert!(verify_domain_message_hybrid_v1(
            DOMAIN, b"receipt", &k.public, &signature
        ));
        assert!(!verify_domain_message_hybrid_v1(
            DOMAIN,
            b"receipt!",
            &k.public,
            &signature
        ));
        assert!(!verify_domain_message_hybrid_v1(
            DOMAIN,
            b"receipt",
            &keys(6).public,
            &signature
        ));
        assert!(!verify_domain_message_hybrid_v1(
            DOMAIN,
            b"receipt",
            "pqc1:00:00",
            &signature
        ));
        assert!(!verify_domain_message_hybrid_v1(
            DOMAIN, b"receipt", &k.public, "garbage"
        ));
    }

    #[test]
    fn signatures_are_hedged() {
        let k = keys(5);
        let a = sign_domain_message_hybrid_v1(DOMAIN, b"r", &k.public, &k.ed, &k.ml[..]).unwrap();
        let b = sign_domain_message_hybrid_v1(DOMAIN, b"r", &k.public, &k.ed, &k.ml[..]).unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn mismatched_keys_and_rng_failure_are_refused() {
        let (k, other) = (keys(5), keys(6));
        assert_eq!(
            sign_domain_message_hybrid_v1(DOMAIN, b"r", &k.public, &other.ed, &k.ml[..]),
            Err(TxSigningV3Error::Ed25519KeyMismatch)
        );
        assert_eq!(
            sign_domain_message_hybrid_v1(DOMAIN, b"r", &k.public, &k.ed, &other.ml[..]),
            Err(TxSigningV3Error::SelfCheckFailed)
        );
        let message = hybrid_domain_message_v1(DOMAIN, b"r");
        assert_eq!(
            sign_message_with_randomness(&message, &k.public, &k.ed, &k.ml[..], |_| Err(())),
            Err(TxSigningV3Error::RandomnessUnavailable)
        );
    }
}

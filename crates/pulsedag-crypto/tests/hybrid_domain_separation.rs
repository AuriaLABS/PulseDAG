//! Internal audit (#1601): every message family a hybrid Ed25519 AND ML-DSA-65
//! key can sign, plus the classical Ed25519 checkpoint preimage, starts with a
//! fixed family header, and no header is a prefix of another. Two families can
//! therefore never produce the same bytes, so a signature made for one purpose
//! can never verify for another (PQ-04 D1 key-usage rule).
//!
//! The headers are taken from the real message builders, so a builder whose
//! framing changes, or a new family whose header collides, fails here.
//! Evidence only: not an external review and not PQ-12.

use pulsedag_core::{
    encode_hybrid_public_key_v1,
    native_v3_checkpoint_external_signature::{
        dormant_native_v3_checkpoint_signature_preimage,
        dormant_native_v3_hybrid_checkpoint_preimage, NativeV3CheckpointSignedClaim,
        NativeV3HybridCheckpointPayload, NativeV3HybridCheckpointSigner,
        NativeV3PreviousAuthenticatedPosition,
    },
    pq_address_from_commitment_v1,
    tx_v3::TRANSACTION_VERSION_V3,
    tx_v3_bin::{signature_message_v3_bin, TX_SIGNATURE_V3_DOMAIN},
    ChainBindingV3, OutPoint, Transaction, TxInput, TxOutput,
};
use pulsedag_crypto::{
    hybrid_message_signing::{hybrid_domain_message_v1, HybridMessageDomainV1},
    ml_dsa_65,
};

fn u32_le(value: usize) -> [u8; 4] {
    u32::try_from(value).unwrap().to_le_bytes()
}

fn u32_be(value: usize) -> [u8; 4] {
    u32::try_from(value).unwrap().to_be_bytes()
}

fn u64_le(value: usize) -> [u8; 8] {
    u64::try_from(value).unwrap().to_le_bytes()
}

fn header(prefix: &[u8], domain: &[u8]) -> Vec<u8> {
    [prefix, domain].concat()
}

struct Family {
    name: &'static str,
    header: Vec<u8>,
    sample: Vec<u8>,
}

fn families() -> Vec<Family> {
    let chain = "ab".repeat(32);
    let binding = ChainBindingV3::new(&chain, [0x11; 32]).unwrap();
    let ed_public = ed25519_dalek::SigningKey::from_bytes(&[0x21; 32])
        .verifying_key()
        .to_bytes();
    let (ml_public, _) = ml_dsa_65::keygen_from_seed(&[0x22; 32]);

    let tx = Transaction {
        txid: String::new(),
        version: TRANSACTION_VERSION_V3,
        inputs: vec![TxInput {
            previous_output: OutPoint {
                txid: "cd".repeat(32),
                index: 0,
            },
            public_key: encode_hybrid_public_key_v1(&ed_public, &ml_public).unwrap(),
            signature: String::new(),
        }],
        outputs: vec![TxOutput {
            address: pq_address_from_commitment_v1(&[0x33; 32]),
            amount: 5,
        }],
        fee: 1,
        nonce: 7,
    };

    let wallet = HybridMessageDomainV1::WalletBackupVerificationV2;

    let position = NativeV3PreviousAuthenticatedPosition {
        height: 10,
        blue_score: 10,
        sequence: 1,
    };
    let hybrid_checkpoint = NativeV3HybridCheckpointPayload {
        chain_id: chain.clone(),
        genesis_hash: [1; 32],
        checkpoint_hash: [2; 32],
        selected_tip_hash: [3; 32],
        snapshot_sha256: [4; 32],
        consensus_digest: [5; 32],
        monetary_digest: [6; 32],
        position,
    };
    let signer = NativeV3HybridCheckpointSigner {
        ed25519: ed_public,
        ml_dsa_65: ml_public.to_vec(),
    };
    let classical = NativeV3CheckpointSignedClaim {
        chain_id: chain.clone(),
        genesis_hash: [1; 32],
        checkpoint_hash: [2; 32],
        selected_tip_hash: [3; 32],
        snapshot_sha256: [4; 32],
        consensus_digest: [5; 32],
        monetary_digest: [6; 32],
        checkpoint_height: 10,
        blue_score: 10,
        sequence: 1,
        claimed_public_key: ed_public,
        signature: [0; 64],
    };

    let hybrid_checkpoint_domain: &[u8] = b"PulseDAG:checkpoint:native-v3:hybrid:v1";
    let classical_checkpoint_domain: &[u8] =
        b"PulseDAG:NATIVE-V3:DORMANT-EXTERNALLY-PINNED-CHECKPOINT:v1";
    #[cfg_attr(not(feature = "pulsehash-study"), allow(unused_mut))]
    let mut families = vec![
        Family {
            name: "transaction input (PQ-04 D9)",
            header: header(
                &u32_le(TX_SIGNATURE_V3_DOMAIN.len()),
                TX_SIGNATURE_V3_DOMAIN,
            ),
            sample: signature_message_v3_bin(&tx, &binding).unwrap().to_vec(),
        },
        Family {
            name: "wallet domain message (PQ-05 W5)",
            header: header(&u32_be(wallet.tag().len()), wallet.tag()),
            sample: hybrid_domain_message_v1(wallet, b"receipt payload"),
        },
        Family {
            name: "hybrid checkpoint",
            header: header(
                &u64_le(hybrid_checkpoint_domain.len()),
                hybrid_checkpoint_domain,
            ),
            sample: dormant_native_v3_hybrid_checkpoint_preimage(&hybrid_checkpoint, &signer)
                .unwrap(),
        },
        Family {
            name: "classical Ed25519 checkpoint",
            header: header(
                &u64_le(classical_checkpoint_domain.len()),
                classical_checkpoint_domain,
            ),
            sample: dormant_native_v3_checkpoint_signature_preimage(&classical).unwrap(),
        },
    ];
    // Feature-gated in pulsedag-core; CI runs this test with and without it.
    #[cfg(feature = "pulsehash-study")]
    families.push(Family {
        name: "PulseHash startup pin study",
        header: b"PulseDAG/PulseHash/startup-pin-study/v1".to_vec(),
        sample: pulsedag_core::pulsehash_startup_study::StartupPin::new(binding, [7; 32], [8; 32])
            .unwrap()
            .payload()
            .to_vec(),
    });
    families
}

#[test]
fn every_builder_emits_its_family_header() {
    for family in families() {
        assert!(
            family.sample.starts_with(&family.header),
            "{} does not start with its header",
            family.name
        );
    }
}

#[test]
fn no_family_header_is_a_prefix_of_another() {
    let families = families();
    for a in &families {
        for b in &families {
            if a.name != b.name {
                assert!(
                    !b.header.starts_with(&a.header),
                    "{} header is a prefix of {}",
                    a.name,
                    b.name
                );
            }
        }
    }
}

#[test]
fn the_first_four_bytes_already_separate_every_family() {
    let mut seen = std::collections::BTreeMap::new();
    for family in families() {
        let first: [u8; 4] = family.header[..4].try_into().unwrap();
        if let Some(other) = seen.insert(first, family.name) {
            panic!("{} and {} share their first four bytes", other, family.name);
        }
    }
}

#[test]
fn the_wallet_domain_tag_is_not_a_transaction_or_checkpoint_domain() {
    // Adding a wallet domain is a reviewed protocol change: its tag must stay
    // distinct from every other PulseDAG signing domain.
    let tag = HybridMessageDomainV1::WalletBackupVerificationV2.tag();
    for other in [
        TX_SIGNATURE_V3_DOMAIN,
        b"PulseDAG:checkpoint:native-v3:hybrid:v1".as_slice(),
        b"PulseDAG/PulseHash/startup-pin-study/v1".as_slice(),
    ] {
        assert_ne!(tag, other);
    }
}

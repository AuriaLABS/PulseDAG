//! PQ-01/PQ-03 (#1601): frozen D9 vector for network and genesis separation.
//!
//! Test keys only. One input is signed with strict Ed25519 and pure ML-DSA-65
//! (empty context) over the 100-byte D9 message under three bindings: the base
//! (chain, genesis), a foreign chain with the same genesis, and the same chain
//! with a foreign genesis. The transaction body is identical in all three, so
//! the binding is the only change.
//!
//! The hybrid verifier checks Ed25519 first and stops on failure, so a combined
//! rejection never shows that ML-DSA also rejects. Each component is therefore
//! also verified on its own for every (message binding, signature binding) pair,
//! and every mix of components is put through `verify_transaction_authorization_v3`.
//! `scripts/pq_d9_network_genesis_check.py` re-verifies the fixture with
//! independent Ed25519 (OpenSSL) and ML-DSA-65 (dilithium-py) implementations.
//!
//! Regenerate (only when the D9 definition changes, with review):
//! `PULSEDAG_WRITE_D9_VECTORS=1 cargo test -p pulsedag-core --test pq_d9_network_genesis_vectors`

use ed25519_dalek::{Signature, SigningKey, VerifyingKey};
use pulsedag_core::{
    encode_hybrid_public_key_v1, encode_hybrid_signature_v1,
    hybrid_authorization::{
        sign_hybrid, verify_hybrid, HybridAuthSignature, HYBRID_AUTH_FIPS_CONTEXT,
    },
    ml_dsa_65, pq_address_from_commitment_v1,
    tx_v3::{compute_txid_v3, signing_message_v3, TRANSACTION_VERSION_V3},
    tx_v3_bin::{encode_transaction_v3_bin, signing_message_v3_bin, TX_SIGNATURE_V3_DOMAIN},
    verify_transaction_authorization_v3, ChainBindingV3, OutPoint, Transaction, TxInput, TxOutput,
};
use serde_json::{json, Value};
use std::path::PathBuf;

const ED_SECRET: [u8; 32] = [0x31; 32];
const ML_SEED: [u8; 32] = [0x6b; 32];
const BASE_CHAIN: &str = "pulsedag-testnet-v3";
const BASE_GENESIS: [u8; 32] = [0xab; 32];

fn bindings() -> [(&'static str, ChainBindingV3, &'static str, [u8; 32]); 3] {
    let make = |c: &str, g: [u8; 32]| ChainBindingV3::new(c, g).unwrap();
    [
        (
            "base",
            make(BASE_CHAIN, BASE_GENESIS),
            BASE_CHAIN,
            BASE_GENESIS,
        ),
        (
            "foreign-chain",
            make("pulsedag-mainnet-v3", BASE_GENESIS),
            "pulsedag-mainnet-v3",
            BASE_GENESIS,
        ),
        (
            "foreign-genesis",
            make(BASE_CHAIN, [0xcd; 32]),
            BASE_CHAIN,
            [0xcd; 32],
        ),
    ]
}

struct Keys {
    ed_public: [u8; 32],
    ml_public: Vec<u8>,
    ml_secret: Vec<u8>,
    envelope: String,
}

fn keys() -> Keys {
    let ed_public = SigningKey::from_bytes(&ED_SECRET)
        .verifying_key()
        .to_bytes();
    let (ml_public, ml_secret) = ml_dsa_65::keygen_from_seed(&ML_SEED);
    Keys {
        ed_public,
        envelope: encode_hybrid_public_key_v1(&ed_public, &ml_public).unwrap(),
        ml_public: ml_public.to_vec(),
        ml_secret: ml_secret.to_vec(),
    }
}

fn unsigned_tx(keys: &Keys) -> Transaction {
    Transaction {
        txid: String::new(),
        version: TRANSACTION_VERSION_V3,
        inputs: vec![TxInput {
            previous_output: OutPoint {
                txid: "5a".repeat(32),
                index: 3,
            },
            public_key: keys.envelope.clone(),
            signature: String::new(),
        }],
        outputs: vec![TxOutput {
            address: pq_address_from_commitment_v1(&[0x77; 32]),
            amount: 90_000,
        }],
        fee: 125,
        nonce: 9,
    }
}

fn with_signature(tx: &Transaction, ed: &[u8; 64], ml: &[u8]) -> Transaction {
    let mut tx = tx.clone();
    tx.inputs[0].signature = encode_hybrid_signature_v1(ed, ml).unwrap();
    tx
}

fn ed_ok(public: &[u8; 32], message: &[u8], sig: &[u8; 64]) -> bool {
    VerifyingKey::from_bytes(public)
        .unwrap()
        .verify_strict(message, &Signature::from_bytes(sig))
        .is_ok()
}

fn lp(bytes: &[u8]) -> Vec<u8> {
    [&(bytes.len() as u32).to_le_bytes()[..], bytes].concat()
}

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/fixtures/pq_d9_network_genesis_vectors.json")
}

#[test]
fn d9_vector_separates_network_and_genesis_per_component() {
    let keys = keys();
    let tx = unsigned_tx(&keys);
    let bindings = bindings();

    let mut preimages = Vec::new();
    let mut messages = Vec::new();
    let mut signatures: Vec<HybridAuthSignature> = Vec::new();
    for (_, binding, chain, genesis) in &bindings {
        let preimage = signing_message_v3_bin(&tx, binding).unwrap();
        // The only difference between bindings is the chain/genesis prefix.
        let domain =
            &preimage[..4 + u32::from_le_bytes(preimage[..4].try_into().unwrap()) as usize];
        let prefix = [domain.to_vec(), lp(chain.as_bytes()), genesis.to_vec()].concat();
        assert!(preimage.starts_with(&prefix));
        preimages.push((prefix.len(), preimage.clone()));
        let message = signing_message_v3(&tx, binding).unwrap();
        assert_eq!(message.len(), 100);
        assert_eq!(&message[..4], &32u32.to_le_bytes());
        assert_eq!(&message[4..36], TX_SIGNATURE_V3_DOMAIN);
        messages.push(message.clone());
        signatures.push(sign_hybrid(&ED_SECRET, &keys.ml_secret, &message).unwrap());
    }
    let tail = &preimages[0].1[preimages[0].0..];
    for (start, preimage) in &preimages {
        assert_eq!(
            &preimage[*start..],
            tail,
            "transaction body must be identical"
        );
    }
    for i in 0..3 {
        for j in i + 1..3 {
            assert_ne!(messages[i], messages[j]);
        }
    }
    let base_txid = compute_txid_v3(&tx, &bindings[0].1).unwrap();
    assert_ne!(base_txid, compute_txid_v3(&tx, &bindings[1].1).unwrap());
    assert_ne!(base_txid, compute_txid_v3(&tx, &bindings[2].1).unwrap());

    // Every (verification binding m, Ed25519 from binding e, ML-DSA from binding p).
    let mut matrix = Vec::new();
    for (m, (m_name, binding, _, _)) in bindings.iter().enumerate() {
        for (e, (e_name, ..)) in bindings.iter().enumerate() {
            for (p, (p_name, ..)) in bindings.iter().enumerate() {
                let ed = ed_ok(&keys.ed_public, &messages[m], &signatures[e].ed25519);
                let ml = ml_dsa_65::verify(
                    &keys.ml_public,
                    &messages[m],
                    HYBRID_AUTH_FIPS_CONTEXT,
                    &signatures[p].ml_dsa_65,
                );
                assert_eq!(ed, e == m, "ed25519 {m_name}/{e_name}");
                assert_eq!(ml, p == m, "ml-dsa {m_name}/{p_name}");
                let mixed = HybridAuthSignature {
                    ed25519: signatures[e].ed25519,
                    ml_dsa_65: signatures[p].ml_dsa_65.clone(),
                };
                let hybrid = verify_hybrid(&keys.ed_public, &keys.ml_public, &messages[m], &mixed);
                let signed = with_signature(&tx, &mixed.ed25519, &mixed.ml_dsa_65);
                let authorized = verify_transaction_authorization_v3(&signed, binding).is_ok();
                assert_eq!(hybrid, ed && ml);
                assert_eq!(authorized, ed && ml, "{m_name} ed={e_name} ml={p_name}");
                matrix.push(json!({
                    "verify_under": m_name, "ed25519_from": e_name, "ml_dsa_65_from": p_name,
                    "ed25519_valid": ed, "ml_dsa_65_valid": ml, "authorized": authorized,
                }));
            }
        }
    }
    // Control plus exactly one fully valid pair per binding.
    assert_eq!(matrix.iter().filter(|r| r["authorized"] == true).count(), 3);

    let signed_base = with_signature(&tx, &signatures[0].ed25519, &signatures[0].ml_dsa_65);
    let doc = json!({
        "kind": "PQ-01/PQ-03 D9 network and genesis separation, test keys only",
        "generator": "crates/pulsedag-core/tests/pq_d9_network_genesis_vectors.rs",
        "checker": "scripts/pq_d9_network_genesis_check.py",
        "rules": {
            "message": "u32le(32) || 'PulseDAG:tx-sig:v3:bin1:sha3-512' || SHA3-512(bin1 preimage)",
            "ed25519": "strict (verify_strict)",
            "ml_dsa_65": "pure, empty context, deterministic signing (rnd = 0)",
            "authorization": "Ed25519 AND ML-DSA-65",
        },
        "keys": {
            "ed25519_secret": hex::encode(ED_SECRET),
            "ed25519_public": hex::encode(keys.ed_public),
            "ml_dsa_65_seed": hex::encode(ML_SEED),
            "ml_dsa_65_public": hex::encode(&keys.ml_public),
        },
        "bindings": bindings.iter().enumerate().map(|(i, (name, binding, chain, genesis))| json!({
            "name": name,
            "chain_id": chain,
            "genesis_hash": hex::encode(genesis),
            "preimage_prefix_len": preimages[i].0,
            "preimage": hex::encode(&preimages[i].1),
            "d9_message": hex::encode(&messages[i]),
            "txid": compute_txid_v3(&tx, binding).unwrap(),
            "ed25519_signature": hex::encode(signatures[i].ed25519),
            "ml_dsa_65_signature": hex::encode(&signatures[i].ml_dsa_65),
        })).collect::<Vec<_>>(),
        "signed_base_wire": hex::encode(encode_transaction_v3_bin(&signed_base).unwrap()),
        "matrix": matrix,
    });
    let rendered = serde_json::to_string_pretty(&doc).unwrap() + "\n";
    let path = fixture_path();
    if std::env::var_os("PULSEDAG_WRITE_D9_VECTORS").is_some() {
        std::fs::write(&path, &rendered).unwrap();
    }
    let frozen = std::fs::read_to_string(&path).expect("frozen D9 fixture");
    let frozen: Value = serde_json::from_str(&frozen).unwrap();
    assert_eq!(frozen, doc, "D9 vector drifted from {}", path.display());
}

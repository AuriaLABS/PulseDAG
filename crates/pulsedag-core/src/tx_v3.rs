use sha2::{Digest, Sha256};

use crate::{
    decode_hybrid_public_key_v1, decode_hybrid_signature_v1,
    errors::PulseError,
    tx::{canonical_outpoint_bytes, canonical_tx_input_bytes, canonical_tx_output_bytes},
    types::Transaction,
};

/// Reserved transaction version for the post-quantum hybrid authorization path.
///
/// This module defines canonical bytes only. It does not activate v3 protocol
/// admission and it does not provide ML-DSA verification.
pub const TRANSACTION_VERSION_V3: u32 = 3;

const UNSIGNED_TX_V3_DOMAIN: &[u8] = b"PulseDAG:unsigned-tx:v3:pqc1";
const TX_V3_DOMAIN: &[u8] = b"PulseDAG:tx:v3:pqc1";

fn encode_len_prefixed_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    let len = u32::try_from(bytes.len()).expect("canonical field length exceeds u32::MAX");
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
}

fn encode_len_prefixed_str(out: &mut Vec<u8>, value: &str) {
    encode_len_prefixed_bytes(out, value.as_bytes());
}

/// Length of the genesis block hash bound into every v3 message (PQ-04 D2).
pub const GENESIS_HASH_BYTES_V3: usize = 32;

/// Network identity bound into v3 signing bytes, txid and wtxid (PQ-04 D2, #1601).
///
/// `chain_id` alone is a free-form string that two networks (or a reset testnet)
/// can share; the genesis block hash makes cross-network replay fail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainBindingV3 {
    chain_id: String,
    genesis_hash: [u8; GENESIS_HASH_BYTES_V3],
}

impl ChainBindingV3 {
    /// Fails closed on an empty `chain_id` and on an all-zero (unset) genesis hash.
    pub fn new(
        chain_id: impl Into<String>,
        genesis_hash: [u8; GENESIS_HASH_BYTES_V3],
    ) -> Result<Self, PulseError> {
        let chain_id = chain_id.into();
        if chain_id.is_empty() {
            return Err(PulseError::ChainIdMismatch);
        }
        if genesis_hash == [0u8; GENESIS_HASH_BYTES_V3] {
            return Err(PulseError::InvalidTransaction(
                "transaction/signing v3 requires a non-zero genesis hash".into(),
            ));
        }
        Ok(Self {
            chain_id,
            genesis_hash,
        })
    }

    pub fn chain_id(&self) -> &str {
        &self.chain_id
    }

    pub fn genesis_hash(&self) -> &[u8; GENESIS_HASH_BYTES_V3] {
        &self.genesis_hash
    }
}

fn validate_v3_version(tx: &Transaction) -> Result<(), PulseError> {
    if tx.version != TRANSACTION_VERSION_V3 {
        return Err(PulseError::InvalidTransaction(format!(
            "transaction/signing v3 requires version {TRANSACTION_VERSION_V3}, got {}",
            tx.version
        )));
    }
    Ok(())
}

fn validate_v3_public_key_envelopes(tx: &Transaction) -> Result<(), PulseError> {
    for input in &tx.inputs {
        decode_hybrid_public_key_v1(&input.public_key)?;
    }
    Ok(())
}

fn validate_v3_signature_envelopes(tx: &Transaction) -> Result<(), PulseError> {
    for input in &tx.inputs {
        decode_hybrid_signature_v1(&input.signature)?;
    }
    Ok(())
}

/// Shared v3 encoder. `signed = false` produces the unsigned (signing) bytes,
/// which carry each input's outpoint and hybrid public key but no signature.
fn encode_v3(
    tx: &Transaction,
    chain_id: &str,
    genesis_hash: &[u8; GENESIS_HASH_BYTES_V3],
    signed: bool,
) -> Result<Vec<u8>, PulseError> {
    validate_v3_version(tx)?;
    if chain_id.is_empty() {
        return Err(PulseError::ChainIdMismatch);
    }
    validate_v3_public_key_envelopes(tx)?;
    if signed {
        validate_v3_signature_envelopes(tx)?;
    }

    let mut out = Vec::with_capacity(if signed { 1024 } else { 512 });
    encode_len_prefixed_bytes(
        &mut out,
        if signed {
            TX_V3_DOMAIN
        } else {
            UNSIGNED_TX_V3_DOMAIN
        },
    );
    encode_len_prefixed_str(&mut out, chain_id);
    out.extend_from_slice(genesis_hash);
    out.extend_from_slice(&tx.version.to_le_bytes());

    let input_count = u32::try_from(tx.inputs.len()).expect("input count exceeds u32::MAX");
    out.extend_from_slice(&input_count.to_le_bytes());
    for input in &tx.inputs {
        if signed {
            out.extend_from_slice(&canonical_tx_input_bytes(input));
        } else {
            out.extend_from_slice(&canonical_outpoint_bytes(&input.previous_output));
            encode_len_prefixed_str(&mut out, &input.public_key);
        }
    }

    let output_count = u32::try_from(tx.outputs.len()).expect("output count exceeds u32::MAX");
    out.extend_from_slice(&output_count.to_le_bytes());
    for output in &tx.outputs {
        out.extend_from_slice(&canonical_tx_output_bytes(output));
    }
    out.extend_from_slice(&tx.fee.to_le_bytes());
    out.extend_from_slice(&tx.nonce.to_le_bytes());
    Ok(out)
}

/// Canonical chain- and genesis-bound v3 signing bytes for the reserved hybrid
/// Ed25519 + ML-DSA-65 authorization format.
///
/// Layout: domain, `chain_id`, 32-byte genesis hash, version, inputs (outpoint and
/// hybrid public-key envelope), outputs, fee, nonce. Signatures are absent.
pub fn canonical_unsigned_transaction_bytes_v3(
    tx: &Transaction,
    binding: &ChainBindingV3,
) -> Result<Vec<u8>, PulseError> {
    encode_v3(tx, &binding.chain_id, &binding.genesis_hash, false)
}

/// Canonical chain- and genesis-bound v3 signed transaction bytes (wtxid preimage,
/// relay and block carriage). Cryptographic verification stays outside this
/// non-activating foundation.
pub fn canonical_transaction_bytes_v3(
    tx: &Transaction,
    binding: &ChainBindingV3,
) -> Result<Vec<u8>, PulseError> {
    encode_v3(tx, &binding.chain_id, &binding.genesis_hash, true)
}

/// Exact length of [`canonical_transaction_bytes_v3`] for mempool size policy.
///
/// The genesis hash has a fixed length, so the size does not depend on its value
/// and callers that only know `chain_id` get the exact canonical size. The bytes
/// built here are never hashed, signed or relayed.
pub fn canonical_transaction_len_v3(tx: &Transaction, chain_id: &str) -> Result<usize, PulseError> {
    encode_v3(tx, chain_id, &[0u8; GENESIS_HASH_BYTES_V3], true).map(|bytes| bytes.len())
}

/// Message both hybrid components sign (identical bytes for Ed25519 and ML-DSA-65).
pub fn signing_message_v3(
    tx: &Transaction,
    binding: &ChainBindingV3,
) -> Result<Vec<u8>, PulseError> {
    canonical_unsigned_transaction_bytes_v3(tx, binding)
}

/// Transaction identity (PQ-04 D4): SHA-256 of the **unsigned** canonical bytes.
///
/// Re-signing the same spend (hedged ML-DSA signatures are randomized) does not
/// change the txid.
pub fn compute_txid_v3(tx: &Transaction, binding: &ChainBindingV3) -> Result<String, PulseError> {
    let digest = Sha256::digest(canonical_unsigned_transaction_bytes_v3(tx, binding)?);
    Ok(hex::encode(digest))
}

/// Witness identity (PQ-04 D4): SHA-256 of the **signed** canonical bytes.
///
/// Used for relay de-duplication and block commitments, so authorization bytes
/// are covered.
pub fn compute_wtxid_v3(tx: &Transaction, binding: &ChainBindingV3) -> Result<String, PulseError> {
    let digest = Sha256::digest(canonical_transaction_bytes_v3(tx, binding)?);
    Ok(hex::encode(digest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        encode_hybrid_public_key_v1, encode_hybrid_signature_v1,
        types::{OutPoint, Transaction, TxInput, TxOutput},
        ED25519_PUBLIC_KEY_BYTES, ED25519_SIGNATURE_BYTES, ML_DSA_65_PUBLIC_KEY_BYTES,
        ML_DSA_65_SIGNATURE_BYTES,
    };

    fn sample_v3_transaction() -> Transaction {
        let public_key = encode_hybrid_public_key_v1(
            &[0x11; ED25519_PUBLIC_KEY_BYTES],
            &vec![0x22; ML_DSA_65_PUBLIC_KEY_BYTES],
        )
        .unwrap();
        let signature = encode_hybrid_signature_v1(
            &[0x33; ED25519_SIGNATURE_BYTES],
            &vec![0x44; ML_DSA_65_SIGNATURE_BYTES],
        )
        .unwrap();

        Transaction {
            txid: String::new(),
            version: TRANSACTION_VERSION_V3,
            inputs: vec![TxInput {
                previous_output: OutPoint {
                    txid: "11".repeat(32),
                    index: 2,
                },
                public_key,
                signature,
            }],
            outputs: vec![TxOutput {
                address: "pulseq1recipient".into(),
                amount: 42,
            }],
            fee: 3,
            nonce: 9,
        }
    }

    fn binding(chain_id: &str, genesis_byte: u8) -> ChainBindingV3 {
        ChainBindingV3::new(chain_id, [genesis_byte; GENESIS_HASH_BYTES_V3]).unwrap()
    }

    fn testnet() -> ChainBindingV3 {
        binding("pulsedag-testnet-v3", 0xab)
    }

    #[test]
    fn v3_signing_and_ids_are_chain_bound() {
        let tx = sample_v3_transaction();
        let mainnet = binding("pulsedag-mainnet-v3", 0xab);

        assert_ne!(
            signing_message_v3(&tx, &testnet()).unwrap(),
            signing_message_v3(&tx, &mainnet).unwrap()
        );
        assert_ne!(
            compute_txid_v3(&tx, &testnet()).unwrap(),
            compute_txid_v3(&tx, &mainnet).unwrap()
        );
        assert_ne!(
            compute_wtxid_v3(&tx, &testnet()).unwrap(),
            compute_wtxid_v3(&tx, &mainnet).unwrap()
        );
    }

    #[test]
    fn v3_signing_and_ids_are_genesis_bound() {
        // Same chain_id, different genesis (for example a reset testnet).
        let tx = sample_v3_transaction();
        let reset = binding("pulsedag-testnet-v3", 0xcd);

        assert_ne!(
            signing_message_v3(&tx, &testnet()).unwrap(),
            signing_message_v3(&tx, &reset).unwrap()
        );
        assert_ne!(
            compute_txid_v3(&tx, &testnet()).unwrap(),
            compute_txid_v3(&tx, &reset).unwrap()
        );
        assert_ne!(
            compute_wtxid_v3(&tx, &testnet()).unwrap(),
            compute_wtxid_v3(&tx, &reset).unwrap()
        );
    }

    #[test]
    fn binding_rejects_empty_chain_id_and_zero_genesis() {
        assert!(matches!(
            ChainBindingV3::new("", [1u8; GENESIS_HASH_BYTES_V3]),
            Err(PulseError::ChainIdMismatch)
        ));
        assert!(matches!(
            ChainBindingV3::new("pulsedag-testnet-v3", [0u8; GENESIS_HASH_BYTES_V3]),
            Err(PulseError::InvalidTransaction(message)) if message.contains("genesis")
        ));
    }

    #[test]
    fn v3_rejects_wrong_version() {
        let mut tx = sample_v3_transaction();
        tx.version = 2;
        assert!(matches!(
            signing_message_v3(&tx, &testnet()),
            Err(PulseError::InvalidTransaction(_))
        ));
        assert!(matches!(
            canonical_transaction_len_v3(&tx, "pulsedag-testnet-v3"),
            Err(PulseError::InvalidTransaction(_))
        ));
    }

    #[test]
    fn txid_ignores_signatures_and_wtxid_covers_them() {
        // D4: re-signing the same spend keeps the txid and changes the wtxid.
        let tx = sample_v3_transaction();
        let mut resigned = tx.clone();
        resigned.inputs[0].signature = encode_hybrid_signature_v1(
            &[0x55; ED25519_SIGNATURE_BYTES],
            &vec![0x66; ML_DSA_65_SIGNATURE_BYTES],
        )
        .unwrap();

        assert_eq!(
            compute_txid_v3(&tx, &testnet()).unwrap(),
            compute_txid_v3(&resigned, &testnet()).unwrap()
        );
        assert_ne!(
            compute_wtxid_v3(&tx, &testnet()).unwrap(),
            compute_wtxid_v3(&resigned, &testnet()).unwrap()
        );
    }

    #[test]
    fn unsigned_bytes_exclude_signatures_and_include_genesis() {
        let tx = sample_v3_transaction();
        let unsigned = signing_message_v3(&tx, &testnet()).unwrap();
        let signature_hex = tx.inputs[0].signature.as_bytes();
        assert!(!unsigned
            .windows(signature_hex.len())
            .any(|w| w == signature_hex));
        assert!(unsigned
            .windows(GENESIS_HASH_BYTES_V3)
            .any(|w| w == [0xab; GENESIS_HASH_BYTES_V3]));
    }

    #[test]
    fn size_helper_matches_signed_bytes_for_any_genesis() {
        let tx = sample_v3_transaction();
        let len = canonical_transaction_len_v3(&tx, "pulsedag-testnet-v3").unwrap();
        for genesis_byte in [0x01, 0xab, 0xff] {
            let bytes =
                canonical_transaction_bytes_v3(&tx, &binding("pulsedag-testnet-v3", genesis_byte))
                    .unwrap();
            assert_eq!(len, bytes.len());
        }
    }

    #[test]
    fn v3_unsigned_bytes_reject_malformed_hybrid_public_key() {
        let mut tx = sample_v3_transaction();
        tx.inputs[0].public_key = "pqc1:00:00".into();

        assert!(matches!(
            signing_message_v3(&tx, &testnet()),
            Err(PulseError::InvalidTransaction(message))
                if message.contains("post-quantum")
        ));
    }

    #[test]
    fn v3_wtxid_rejects_malformed_hybrid_signature() {
        let mut tx = sample_v3_transaction();
        tx.inputs[0].signature = "pqc1:00:00".into();

        assert!(matches!(
            compute_wtxid_v3(&tx, &testnet()),
            Err(PulseError::InvalidTransaction(message))
                if message.contains("post-quantum")
        ));
    }

    /// Regression vector for the PQ-04 layout. Cross-checked against an independent
    /// Python re-encoding; both are written by the same author, so this pins the bytes
    /// but is not third-party evidence.
    #[test]
    fn golden_v3_layout_regression() {
        let tx = sample_v3_transaction();
        let message = signing_message_v3(&tx, &testnet()).unwrap();
        let message_sha256 = hex::encode(Sha256::digest(&message));
        let txid = compute_txid_v3(&tx, &testnet()).unwrap();
        let wtxid = compute_wtxid_v3(&tx, &testnet()).unwrap();

        assert_eq!(message.len(), GOLDEN_MESSAGE_LEN, "signing message length");
        assert_eq!(
            message_sha256, GOLDEN_MESSAGE_SHA256,
            "signing message digest"
        );
        assert_eq!(txid, GOLDEN_TXID, "txid");
        assert_eq!(wtxid, GOLDEN_WTXID, "wtxid");
        assert_eq!(
            txid, message_sha256,
            "txid is SHA-256 of the signing message"
        );
    }

    // Values computed by an independent Python re-encoding of the documented layout
    // (docs/PQ04_CANONICAL_V3_AUTHORIZATION.md), then confirmed by this implementation.
    const GOLDEN_MESSAGE_LEN: usize = 4_193;
    const GOLDEN_MESSAGE_SHA256: &str =
        "f0aa673bdde58ca5ea78fcabfbd247ae0c99f5e72cf70f7cdfbafd9a56cd8abd";
    const GOLDEN_TXID: &str = "f0aa673bdde58ca5ea78fcabfbd247ae0c99f5e72cf70f7cdfbafd9a56cd8abd";
    const GOLDEN_WTXID: &str = "22345e6605fea8e50c7efa815f02286e0330275547e0d699ed712dd563734a05";
}

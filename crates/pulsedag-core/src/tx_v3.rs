use crate::{
    checked_signatures_v3::CheckedSignaturesV3,
    decode_hybrid_public_key_v1, decode_hybrid_signature_v1,
    errors::PulseError,
    hybrid_authorization::{verify_hybrid, HybridAuthSignature},
    tx_v3_bin::{
        compute_txid_v3_bin, compute_wtxid_v3_bin, encode_transaction_v3_bin,
        signature_message_v3_bin,
    },
    types::Transaction,
};

/// Reserved transaction version for the post-quantum hybrid authorization path.
///
/// This module defines canonical bytes and the hybrid authorization check. It does
/// not activate v3 protocol admission; mempool, block and replay wiring is separate.
pub const TRANSACTION_VERSION_V3: u32 = 3;

/// Length of the genesis block hash bound into every v3 message (PQ-04 D2).
pub const GENESIS_HASH_BYTES_V3: usize = 32;

/// **Provisional** bound on `chain_id` bytes in v3 preimages, pending PQ-10.
pub const MAX_CHAIN_ID_BYTES_V3: usize = 64;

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
    /// Fails closed on an empty or over-long `chain_id` and on an all-zero (unset)
    /// genesis hash. Validated once, so every preimage built from it is bounded.
    pub fn new(
        chain_id: impl Into<String>,
        genesis_hash: [u8; GENESIS_HASH_BYTES_V3],
    ) -> Result<Self, PulseError> {
        let chain_id = chain_id.into();
        if chain_id.is_empty() || chain_id.len() > MAX_CHAIN_ID_BYTES_V3 {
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

/// Exact length of the D8 wire bytes ([`encode_transaction_v3_bin`]) for mempool
/// size policy (PQ-04 D8). The wire carries no chain binding, so `chain_id` only
/// fails closed when empty. The transaction must be fully canonical v3.
pub fn canonical_transaction_len_v3(tx: &Transaction, chain_id: &str) -> Result<usize, PulseError> {
    if chain_id.is_empty() || chain_id.len() > MAX_CHAIN_ID_BYTES_V3 {
        return Err(PulseError::ChainIdMismatch);
    }
    encode_transaction_v3_bin(tx).map(|wire| wire.len())
}

/// Message both hybrid components sign (identical bytes for Ed25519 and ML-DSA-65):
/// the fixed-length PQ-04 D9 signature message ([`signature_message_v3_bin`]),
/// 100 bytes over a SHA3-512 digest of the chain- and genesis-bound `bin1`
/// identity preimage. Neither the identity preimage itself nor the former textual
/// `pqc1` preimage authorizes anything. The txid is unchanged by D9.
pub fn signing_message_v3(
    tx: &Transaction,
    binding: &ChainBindingV3,
) -> Result<Vec<u8>, PulseError> {
    signature_message_v3_bin(tx, binding).map(|message| message.to_vec())
}

/// Transaction identity (PQ-04 D4, D8): SHA-256 of the **unsigned** `bin1` preimage.
///
/// Re-signing the same spend (hedged ML-DSA signatures are randomized) does not
/// change the txid.
pub fn compute_txid_v3(tx: &Transaction, binding: &ChainBindingV3) -> Result<String, PulseError> {
    compute_txid_v3_bin(tx, binding)
}

/// Witness identity (PQ-04 D4, D8): SHA-256 of the `bin1` domain, chain binding and
/// **signed** wire bytes.
///
/// Used for relay de-duplication and block commitments, so authorization bytes
/// are covered.
pub fn compute_wtxid_v3(tx: &Transaction, binding: &ChainBindingV3) -> Result<String, PulseError> {
    compute_wtxid_v3_bin(tx, binding)
}

fn authorization_error(reason: String) -> PulseError {
    PulseError::InvalidTransaction(format!("transaction/authorization v3: {reason}"))
}

/// Verifies hybrid Ed25519 **AND** ML-DSA-65 authorization of every input of a v3
/// transaction over the genesis-bound `signing_message_v3` (PQ-03, #1601).
///
/// - Structural checks run for **all** inputs before any signature verification:
///   version, chain binding, at least one input, and every public-key and signature
///   envelope with exact component sizes.
/// - Each input must carry Ed25519 (`verify_strict`) and ML-DSA-65 (empty FIPS
///   context) signatures over the same message; Ed25519 is checked first and a
///   failure skips ML-DSA (PQ-04 D6).
/// - Spent-output ownership (the UTXO's `pulseq1` address equals the address of
///   `input.public_key`) needs the UTXO set and is checked by admission, not here.
pub fn verify_transaction_authorization_v3(
    tx: &Transaction,
    binding: &ChainBindingV3,
) -> Result<(), PulseError> {
    if tx.inputs.is_empty() {
        return Err(authorization_error("at least one input is required".into()));
    }
    let message = signing_message_v3(tx, binding)?;

    let mut decoded = Vec::with_capacity(tx.inputs.len());
    for input in &tx.inputs {
        let keys = decode_hybrid_public_key_v1(&input.public_key)?;
        let signature = decode_hybrid_signature_v1(&input.signature)?;
        decoded.push((keys, signature));
    }

    for (index, (keys, signature)) in decoded.into_iter().enumerate() {
        let ed25519_public: [u8; 32] = keys
            .ed25519
            .as_slice()
            .try_into()
            .map_err(|_| authorization_error(format!("input {index}: Ed25519 key length")))?;
        let ed25519_signature: [u8; 64] =
            signature.ed25519.as_slice().try_into().map_err(|_| {
                authorization_error(format!("input {index}: Ed25519 signature length"))
            })?;
        let hybrid = HybridAuthSignature {
            ed25519: ed25519_signature,
            ml_dsa_65: signature.ml_dsa_65,
        };
        if !verify_hybrid(&ed25519_public, &keys.ml_dsa_65, &message, &hybrid) {
            return Err(authorization_error(format!(
                "input {index}: hybrid signature does not verify"
            )));
        }
    }
    Ok(())
}

/// The same, but signatures that `checked` knows are not verified again.
pub(crate) fn verify_transaction_authorization_once_v3(
    tx: &Transaction,
    binding: &ChainBindingV3,
    checked: &CheckedSignaturesV3,
) -> Result<(), PulseError> {
    let key = CheckedSignaturesV3::key(&signing_message_v3(tx, binding)?, tx);
    if !checked.contains(&key) {
        verify_transaction_authorization_v3(tx, binding)?;
        checked.remember(key);
    }
    Ok(())
}

/// Read-only, dormant spend candidate. The caller must supply an authenticated
/// UTXO view containing only outputs eligible at the candidate's monetary score.
/// This is not a state writer, maturity oracle, wire decoder or runtime entry.
/// Resource bounds must be enforced before calling it.
pub fn validate_dormant_hybrid_utxo_spend_v3(
    tx: &Transaction,
    binding: &ChainBindingV3,
    eligible_utxos: &std::collections::BTreeMap<crate::types::OutPoint, crate::types::Utxo>,
    checked: &CheckedSignaturesV3,
) -> Result<(), PulseError> {
    if tx.inputs.is_empty() || tx.outputs.is_empty() {
        return Err(authorization_error("empty spend inputs or outputs".into()));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut input_sum = 0u64;
    for input in &tx.inputs {
        if !seen.insert(&input.previous_output) {
            return Err(authorization_error("duplicate input outpoint".into()));
        }
        let utxo = eligible_utxos
            .get(&input.previous_output)
            .ok_or_else(|| authorization_error("missing or ineligible UTXO".into()))?;
        if utxo.outpoint != input.previous_output || utxo.amount == 0 {
            return Err(authorization_error("invalid UTXO record".into()));
        }
        crate::pqc::validate_pq_address_for_hybrid_public_key_v1(&utxo.address, &input.public_key)?;
        input_sum = input_sum
            .checked_add(utxo.amount)
            .ok_or_else(|| authorization_error("input sum overflow".into()))?;
    }
    let mut output_sum = tx.fee;
    for output in &tx.outputs {
        crate::pqc::decode_pq_address_v1(&output.address)?;
        if output.amount == 0 {
            return Err(authorization_error("zero-valued spend output".into()));
        }
        output_sum = output_sum
            .checked_add(output.amount)
            .ok_or_else(|| authorization_error("output and fee sum overflow".into()))?;
    }
    if input_sum != output_sum {
        return Err(authorization_error("input/output/fee mismatch".into()));
    }
    if compute_txid_v3(tx, binding)? != tx.txid {
        return Err(authorization_error("stable txid mismatch".into()));
    }
    verify_transaction_authorization_once_v3(tx, binding, checked)
}

/// In-memory trial transition; not a durable writer or a consensus admission path.
/// The supplied full view and eligibility set must be independently authenticated
/// at the same monetary score. Historical txid uniqueness, resource bounds,
/// maturity, canonical DAG order and fee settlement are caller obligations.
/// No returned error can partially modify the view.
pub fn apply_dormant_hybrid_utxo_spend_v3(
    tx: &Transaction,
    binding: &ChainBindingV3,
    view: &mut std::collections::BTreeMap<crate::types::OutPoint, crate::types::Utxo>,
    eligible: &std::collections::BTreeSet<crate::types::OutPoint>,
    height: u64,
) -> Result<u64, PulseError> {
    let mut inputs = std::collections::BTreeMap::new();
    for input in &tx.inputs {
        let outpoint = &input.previous_output;
        if !eligible.contains(outpoint) {
            return Err(authorization_error("ineligible input outpoint".into()));
        }
        let utxo = view
            .get(outpoint)
            .ok_or_else(|| authorization_error("missing input outpoint".into()))?;
        inputs.insert(outpoint.clone(), utxo.clone());
    }
    validate_dormant_hybrid_utxo_spend_v3(tx, binding, &inputs, &CheckedSignaturesV3::default())?;

    let mut created = Vec::with_capacity(tx.outputs.len());
    for (index, output) in tx.outputs.iter().enumerate() {
        let index = u32::try_from(index)
            .map_err(|_| authorization_error("output index overflow".into()))?;
        let outpoint = crate::types::OutPoint {
            txid: tx.txid.clone(),
            index,
        };
        // Include immature and input records in the collision check.
        if view.contains_key(&outpoint) {
            return Err(authorization_error("output outpoint collision".into()));
        }
        created.push(crate::types::Utxo {
            outpoint,
            address: output.address.clone(),
            amount: output.amount,
            coinbase: false,
            height,
        });
    }

    // All fallible validation completed, no error path below this boundary.
    for outpoint in inputs.keys() {
        view.remove(outpoint);
    }
    for output in created {
        view.insert(output.outpoint.clone(), output);
    }
    Ok(tx.fee)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        encode_hybrid_public_key_v1, encode_hybrid_signature_v1, pq_address_from_commitment_v1,
        types::{OutPoint, Transaction, TxInput, TxOutput},
        ED25519_PUBLIC_KEY_BYTES, ED25519_SIGNATURE_BYTES, ML_DSA_65_PUBLIC_KEY_BYTES,
        ML_DSA_65_SIGNATURE_BYTES,
    };

    use sha2::{Digest, Sha256};

    /// Canonical `pulseq1` address for test outputs (D8 rejects placeholders).
    fn address(byte: u8) -> String {
        pq_address_from_commitment_v1(&[byte; 32])
    }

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
                address: address(0x77),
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
        assert!(ChainBindingV3::new("c".repeat(MAX_CHAIN_ID_BYTES_V3), [1u8; 32]).is_ok());
        assert!(matches!(
            ChainBindingV3::new("c".repeat(MAX_CHAIN_ID_BYTES_V3 + 1), [1u8; 32]),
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
        // The identity preimage carries the binding; D9 signs a digest of it.
        let unsigned = crate::tx_v3_bin::signing_message_v3_bin(&tx, &testnet()).unwrap();
        let ml_signature = [0x44; ML_DSA_65_SIGNATURE_BYTES];
        assert!(!unsigned
            .windows(ml_signature.len())
            .any(|w| w == ml_signature));
        assert!(unsigned
            .windows(GENESIS_HASH_BYTES_V3)
            .any(|w| w == [0xab; GENESIS_HASH_BYTES_V3]));
    }

    #[test]
    fn mempool_size_is_the_exact_d8_wire_length() {
        let tx = sample_v3_transaction();
        let len = canonical_transaction_len_v3(&tx, "pulsedag-testnet-v3").unwrap();
        assert_eq!(len, encode_transaction_v3_bin(&tx).unwrap().len());
        assert_eq!(Some(len), crate::tx_v3_bin::transaction_v3_bin_len(1, 1));
        assert!(matches!(
            canonical_transaction_len_v3(&tx, ""),
            Err(PulseError::ChainIdMismatch)
        ));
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

    /// PQ-04 D8 + D9: identities are the `bin1` definitions (txid = SHA-256 of the
    /// identity preimage, unchanged by D9), and both components sign the fixed
    /// 100-byte D9 message over a SHA3-512 digest of that same preimage.
    #[test]
    fn v3_identities_are_the_d8_bin1_identities() {
        use sha3::Sha3_512;
        let tx = sample_v3_transaction();
        let preimage = crate::tx_v3_bin::signing_message_v3_bin(&tx, &testnet()).unwrap();
        let message = signing_message_v3(&tx, &testnet()).unwrap();
        assert_eq!(
            message,
            crate::tx_v3_bin::signature_message_v3_bin(&tx, &testnet())
                .unwrap()
                .to_vec()
        );
        assert_eq!(message.len(), crate::tx_v3_bin::SIGNATURE_MESSAGE_V3_BYTES);
        assert_eq!(message.len(), 100);
        assert_eq!(&message[..4], &32u32.to_le_bytes());
        assert_eq!(&message[4..36], b"PulseDAG:tx-sig:v3:bin1:sha3-512");
        assert_eq!(&message[36..], Sha3_512::digest(&preimage).as_slice());
        // The retired direct message started with u32 LE 28 and the bin1 tag.
        assert_eq!(&preimage[..4], &28u32.to_le_bytes());
        assert_ne!(&message[..4], &preimage[..4]);
        assert_eq!(
            compute_txid_v3(&tx, &testnet()).unwrap(),
            hex::encode(Sha256::digest(&preimage))
        );
        assert_eq!(
            compute_wtxid_v3(&tx, &testnet()).unwrap(),
            crate::tx_v3_bin::compute_wtxid_v3_bin(&tx, &testnet()).unwrap()
        );
    }

    /// The retired textual preimage (domain `PulseDAG:unsigned-tx:v3:pqc1`), rebuilt
    /// here only to prove it no longer authorizes: no dual-format fallback.
    fn legacy_pqc1_unsigned_preimage(tx: &Transaction, binding: &ChainBindingV3) -> Vec<u8> {
        fn put(out: &mut Vec<u8>, bytes: &[u8]) {
            out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            out.extend_from_slice(bytes);
        }
        let mut out = Vec::new();
        put(&mut out, b"PulseDAG:unsigned-tx:v3:pqc1");
        put(&mut out, binding.chain_id().as_bytes());
        out.extend_from_slice(binding.genesis_hash());
        out.extend_from_slice(&tx.version.to_le_bytes());
        out.extend_from_slice(&(tx.inputs.len() as u32).to_le_bytes());
        for input in &tx.inputs {
            out.extend_from_slice(&crate::tx::canonical_outpoint_bytes(&input.previous_output));
            put(&mut out, input.public_key.as_bytes());
        }
        out.extend_from_slice(&(tx.outputs.len() as u32).to_le_bytes());
        for output in &tx.outputs {
            out.extend_from_slice(&crate::tx::canonical_tx_output_bytes(output));
        }
        out.extend_from_slice(&tx.fee.to_le_bytes());
        out.extend_from_slice(&tx.nonce.to_le_bytes());
        out
    }

    #[test]
    fn signature_over_the_retired_textual_preimage_is_rejected() {
        let (a, b) = (signer(0x21), signer(0x42));
        let mut tx = unsigned_two_input_tx(&a, &b);
        let legacy = legacy_pqc1_unsigned_preimage(&tx, &testnet());
        assert_ne!(legacy, signing_message_v3(&tx, &testnet()).unwrap());
        for (index, key) in [(0, &a), (1, &b)] {
            let sig = crate::hybrid_authorization::sign_hybrid(
                &key.ed25519_secret,
                &key.ml_dsa_65_secret[..],
                &legacy,
            )
            .unwrap();
            tx.inputs[index].signature =
                encode_hybrid_signature_v1(&sig.ed25519, &sig.ml_dsa_65).unwrap();
        }
        assert_auth_failure(
            verify_transaction_authorization_v3(&tx, &testnet()),
            "input 0: hybrid signature does not verify",
        );
        // Same keys over the D8 message: accepted, so the failure is the domain alone.
        sign_input(&mut tx, 0, &a, &testnet());
        sign_input(&mut tx, 1, &b, &testnet());
        verify_transaction_authorization_v3(&tx, &testnet()).unwrap();
    }

    /// PQ-04 D9: a signature made directly over the D8 identity preimage (the
    /// pre-D9 signed message) no longer authorizes. Same keys over the D9 message
    /// verify, so the failure is the message alone. No fallback.
    #[test]
    fn signature_over_the_pre_d9_direct_preimage_is_rejected() {
        let (a, b) = (signer(0x21), signer(0x42));
        let mut tx = unsigned_two_input_tx(&a, &b);
        let direct = crate::tx_v3_bin::signing_message_v3_bin(&tx, &testnet()).unwrap();
        for (index, key) in [(0, &a), (1, &b)] {
            let sig = crate::hybrid_authorization::sign_hybrid(
                &key.ed25519_secret,
                &key.ml_dsa_65_secret[..],
                &direct,
            )
            .unwrap();
            tx.inputs[index].signature =
                encode_hybrid_signature_v1(&sig.ed25519, &sig.ml_dsa_65).unwrap();
        }
        assert_auth_failure(
            verify_transaction_authorization_v3(&tx, &testnet()),
            "input 0: hybrid signature does not verify",
        );
        sign_input(&mut tx, 0, &a, &testnet());
        sign_input(&mut tx, 1, &b, &testnet());
        verify_transaction_authorization_v3(&tx, &testnet()).unwrap();
    }

    /// PQ-04 D9: each component, verified on its own, accepts exactly the D9 message.
    #[test]
    fn both_components_sign_the_same_d9_message() {
        use ed25519_dalek::{Signature, VerifyingKey};
        let (tx, _, _) = signed_tx();
        let message = signing_message_v3(&tx, &testnet()).unwrap();
        let preimage = crate::tx_v3_bin::signing_message_v3_bin(&tx, &testnet()).unwrap();
        for input in &tx.inputs {
            let keys = crate::decode_hybrid_public_key_v1(&input.public_key).unwrap();
            let sig = crate::decode_hybrid_signature_v1(&input.signature).unwrap();
            let ed_key: [u8; 32] = keys.ed25519.as_slice().try_into().unwrap();
            let ed_sig: [u8; 64] = sig.ed25519.as_slice().try_into().unwrap();
            let vk = VerifyingKey::from_bytes(&ed_key).unwrap();
            let ed_sig = Signature::from_bytes(&ed_sig);
            assert!(vk.verify_strict(&message, &ed_sig).is_ok());
            assert!(vk.verify_strict(&preimage, &ed_sig).is_err());
            assert!(crate::ml_dsa_65::verify(
                &keys.ml_dsa_65,
                &message,
                crate::hybrid_authorization::HYBRID_AUTH_FIPS_CONTEXT,
                &sig.ml_dsa_65
            ));
            assert!(!crate::ml_dsa_65::verify(
                &keys.ml_dsa_65,
                &preimage,
                crate::hybrid_authorization::HYBRID_AUTH_FIPS_CONTEXT,
                &sig.ml_dsa_65
            ));
        }
    }

    /// PQ-04 D9: chain and genesis stay bound through the digest.
    #[test]
    fn d9_message_binds_chain_and_genesis() {
        let tx = sample_v3_transaction();
        let base = signing_message_v3(&tx, &testnet()).unwrap();
        let other_genesis = ChainBindingV3::new("pulsedag-testnet-v3", [0xcd; 32]).unwrap();
        let other_chain = ChainBindingV3::new("pulsedag-other-v3", [0xab; 32]).unwrap();
        assert_ne!(base, signing_message_v3(&tx, &other_genesis).unwrap());
        assert_ne!(base, signing_message_v3(&tx, &other_chain).unwrap());
        let (signed, _, _) = signed_tx();
        assert!(verify_transaction_authorization_v3(&signed, &other_genesis).is_err());
        assert!(verify_transaction_authorization_v3(&signed, &other_chain).is_err());
    }

    // ---- PQ-03: real hybrid signatures over signing_message_v3 ----

    struct TestSigner {
        ed25519_secret: [u8; 32],
        ml_dsa_65_secret: Box<[u8; crate::ml_dsa_65::SECRET_KEY_BYTES]>,
        public_key: String,
    }

    fn signer(seed: u8) -> TestSigner {
        let ed25519_secret = [seed; 32];
        let ed_public = ed25519_dalek::SigningKey::from_bytes(&ed25519_secret)
            .verifying_key()
            .to_bytes();
        let (ml_public, ml_secret) = crate::ml_dsa_65::keygen_from_seed(&[seed ^ 0x5a; 32]);
        TestSigner {
            ed25519_secret,
            ml_dsa_65_secret: Box::new(ml_secret),
            public_key: encode_hybrid_public_key_v1(&ed_public, &ml_public).unwrap(),
        }
    }

    fn unsigned_two_input_tx(a: &TestSigner, b: &TestSigner) -> Transaction {
        let input = |txid_byte: &str, index: u32, public_key: &str| TxInput {
            previous_output: OutPoint {
                txid: txid_byte.repeat(32),
                index,
            },
            public_key: public_key.to_string(),
            signature: String::new(),
        };
        Transaction {
            txid: String::new(),
            version: TRANSACTION_VERSION_V3,
            inputs: vec![input("aa", 0, &a.public_key), input("bb", 1, &b.public_key)],
            outputs: vec![
                TxOutput {
                    address: address(0x71),
                    amount: 1_000,
                },
                TxOutput {
                    address: address(0x72),
                    amount: 250,
                },
            ],
            fee: 7,
            nonce: 11,
        }
    }

    fn sign_input(
        tx: &mut Transaction,
        index: usize,
        signer: &TestSigner,
        binding: &ChainBindingV3,
    ) {
        let message = signing_message_v3(tx, binding).unwrap();
        let sig = crate::hybrid_authorization::sign_hybrid(
            &signer.ed25519_secret,
            &signer.ml_dsa_65_secret[..],
            &message,
        )
        .unwrap();
        tx.inputs[index].signature =
            encode_hybrid_signature_v1(&sig.ed25519, &sig.ml_dsa_65).unwrap();
    }

    fn signed_tx() -> (Transaction, TestSigner, TestSigner) {
        let (a, b) = (signer(0x21), signer(0x42));
        let mut tx = unsigned_two_input_tx(&a, &b);
        sign_input(&mut tx, 0, &a, &testnet());
        sign_input(&mut tx, 1, &b, &testnet());
        (tx, a, b)
    }

    fn assert_auth_failure(result: Result<(), PulseError>, expected: &str) {
        match result {
            Err(PulseError::InvalidTransaction(message)) => {
                assert!(message.contains(expected), "unexpected error: {message}")
            }
            other => panic!("expected failure containing {expected:?}, got {other:?}"),
        }
    }

    #[test]
    fn real_hybrid_two_input_transaction_verifies() {
        let (tx, _, _) = signed_tx();
        verify_transaction_authorization_v3(&tx, &testnet()).unwrap();
    }

    #[test]
    fn wrong_chain_or_genesis_binding_fails() {
        let (tx, _, _) = signed_tx();
        assert_auth_failure(
            verify_transaction_authorization_v3(&tx, &binding("pulsedag-mainnet-v3", 0xab)),
            "input 0: hybrid signature does not verify",
        );
        assert_auth_failure(
            verify_transaction_authorization_v3(&tx, &binding("pulsedag-testnet-v3", 0xcd)),
            "input 0: hybrid signature does not verify",
        );
    }

    #[test]
    fn tampering_after_signing_fails() {
        let (mut tx, _, _) = signed_tx();
        tx.outputs[0].amount += 1;
        assert_auth_failure(
            verify_transaction_authorization_v3(&tx, &testnet()),
            "input 0",
        );
        let (mut tx, _, _) = signed_tx();
        tx.fee -= 1;
        assert_auth_failure(
            verify_transaction_authorization_v3(&tx, &testnet()),
            "input 0",
        );
    }

    #[test]
    fn signatures_swapped_between_inputs_fail() {
        let (mut tx, _, _) = signed_tx();
        let first = tx.inputs[0].signature.clone();
        tx.inputs[0].signature = tx.inputs[1].signature.clone();
        tx.inputs[1].signature = first;
        assert_auth_failure(
            verify_transaction_authorization_v3(&tx, &testnet()),
            "input 0",
        );
    }

    #[test]
    fn ml_dsa_component_from_another_key_fails() {
        // Valid Ed25519 for input 0, but its ML-DSA part is input 1's valid signature.
        let (mut tx, _, _) = signed_tx();
        let ed_a = tx.inputs[0]
            .signature
            .split(':')
            .nth(1)
            .unwrap()
            .to_string();
        let ml_b = tx.inputs[1]
            .signature
            .split(':')
            .nth(2)
            .unwrap()
            .to_string();
        tx.inputs[0].signature = format!("pqc1:{ed_a}:{ml_b}");
        assert_auth_failure(
            verify_transaction_authorization_v3(&tx, &testnet()),
            "input 0",
        );
    }

    #[test]
    fn zeroed_ed25519_component_fails() {
        let (mut tx, _, _) = signed_tx();
        let ml = tx.inputs[1]
            .signature
            .split(':')
            .nth(2)
            .unwrap()
            .to_string();
        tx.inputs[1].signature = format!("pqc1:{}:{ml}", "00".repeat(ED25519_SIGNATURE_BYTES));
        assert_auth_failure(
            verify_transaction_authorization_v3(&tx, &testnet()),
            "input 1",
        );
    }

    #[test]
    fn weak_ed25519_key_with_valid_ml_dsa_fails() {
        // Identity Ed25519 key with R = identity, S = 0 passes non-strict verify for any
        // message; with a genuine ML-DSA signature it must still be rejected.
        let real = signer(0x21);
        let ml_public = real.public_key.split(':').nth(2).unwrap().to_string();
        let mut weak_ed = [0u8; ED25519_PUBLIC_KEY_BYTES];
        weak_ed[0] = 1;
        let weak_public = format!("pqc1:{}:{ml_public}", hex::encode(weak_ed));
        let b = signer(0x42);
        let mut tx = unsigned_two_input_tx(&real, &b);
        tx.inputs[0].public_key = weak_public;
        sign_input(&mut tx, 1, &b, &testnet());
        let message = signing_message_v3(&tx, &testnet()).unwrap();
        let ml_sig =
            crate::ml_dsa_65::sign_with_rnd(&real.ml_dsa_65_secret[..], &[0u8; 32], &message, b"")
                .unwrap();
        let mut forged_ed = [0u8; ED25519_SIGNATURE_BYTES];
        forged_ed[0] = 1;
        tx.inputs[0].signature = encode_hybrid_signature_v1(&forged_ed, &ml_sig).unwrap();
        assert_auth_failure(
            verify_transaction_authorization_v3(&tx, &testnet()),
            "input 0",
        );
    }

    #[test]
    fn structural_errors_are_reported_before_any_signature_check() {
        // Input 0 has a well-formed but invalid signature; input 1 is malformed. The
        // structural error for input 1 must win, proving no crypto ran first.
        let (mut tx, _, _) = signed_tx();
        tx.outputs[0].amount += 1;
        tx.inputs[1].signature = "pqc1:00:00".into();
        assert_auth_failure(
            verify_transaction_authorization_v3(&tx, &testnet()),
            "post-quantum",
        );
    }

    #[test]
    fn dormant_hybrid_spend_binds_ownership_and_conserves_value() {
        use crate::types::Utxo;
        use std::collections::BTreeMap;

        let (mut tx, a, b) = signed_tx();
        let address_a = crate::pqc::address_from_hybrid_public_key_v1(&a.public_key).unwrap();
        let address_b = crate::pqc::address_from_hybrid_public_key_v1(&b.public_key).unwrap();
        tx.outputs[0].address = address_a.clone();
        tx.outputs[1].address = address_b.clone();
        sign_input(&mut tx, 0, &a, &testnet());
        sign_input(&mut tx, 1, &b, &testnet());
        tx.txid = compute_txid_v3(&tx, &testnet()).unwrap();
        let mut utxos = BTreeMap::new();
        for (index, address, amount) in [(0, address_a, 1000), (1, address_b, 257)] {
            let outpoint = tx.inputs[index].previous_output.clone();
            utxos.insert(
                outpoint.clone(),
                Utxo {
                    outpoint,
                    address,
                    amount,
                    coinbase: false,
                    height: 1,
                },
            );
        }
        validate_dormant_hybrid_utxo_spend_v3(&tx, &testnet(), &utxos, &Default::default())
            .unwrap();

        let mut wrong_owner = utxos.clone();
        wrong_owner
            .get_mut(&tx.inputs[0].previous_output)
            .unwrap()
            .address = tx.outputs[1].address.clone();
        assert!(validate_dormant_hybrid_utxo_spend_v3(
            &tx,
            &testnet(),
            &wrong_owner,
            &Default::default()
        )
        .is_err());
        let mut missing = utxos.clone();
        missing.remove(&tx.inputs[0].previous_output);
        assert!(validate_dormant_hybrid_utxo_spend_v3(
            &tx,
            &testnet(),
            &missing,
            &Default::default()
        )
        .is_err());

        let mut duplicate = tx.clone();
        duplicate.inputs[1] = duplicate.inputs[0].clone();
        assert!(validate_dormant_hybrid_utxo_spend_v3(
            &duplicate,
            &testnet(),
            &utxos,
            &Default::default()
        )
        .is_err());
        let mut inflation = tx.clone();
        inflation.outputs[0].amount += 1;
        sign_input(&mut inflation, 0, &a, &testnet());
        sign_input(&mut inflation, 1, &b, &testnet());
        inflation.txid = compute_txid_v3(&inflation, &testnet()).unwrap();
        assert!(validate_dormant_hybrid_utxo_spend_v3(
            &inflation,
            &testnet(),
            &utxos,
            &Default::default()
        )
        .is_err());
        let mut overflow = utxos.clone();
        overflow
            .get_mut(&tx.inputs[0].previous_output)
            .unwrap()
            .amount = u64::MAX;
        assert!(validate_dormant_hybrid_utxo_spend_v3(
            &tx,
            &testnet(),
            &overflow,
            &Default::default()
        )
        .is_err());

        let mut bad_signature = tx.clone();
        bad_signature.inputs[0].signature = tx.inputs[1].signature.clone();
        assert!(validate_dormant_hybrid_utxo_spend_v3(
            &bad_signature,
            &testnet(),
            &utxos,
            &Default::default()
        )
        .is_err());
        assert_eq!(utxos.len(), 2);
    }

    #[test]
    fn dormant_hybrid_spend_applies_atomically_and_rejects_replay() {
        use crate::types::Utxo;
        use std::collections::{BTreeMap, BTreeSet};

        let (mut tx, a, b) = signed_tx();
        let address_a = crate::pqc::address_from_hybrid_public_key_v1(&a.public_key).unwrap();
        let address_b = crate::pqc::address_from_hybrid_public_key_v1(&b.public_key).unwrap();
        tx.outputs[0].address = address_a.clone();
        tx.outputs[1].address = address_b.clone();
        sign_input(&mut tx, 0, &a, &testnet());
        sign_input(&mut tx, 1, &b, &testnet());
        tx.txid = compute_txid_v3(&tx, &testnet()).unwrap();
        // PQ-04 D8: the spend reaches the transition as wire bytes; the stable
        // identity is recomputed after decoding, never carried.
        let tx = {
            let wire = encode_transaction_v3_bin(&tx).unwrap();
            let mut received = crate::tx_v3_bin::decode_transaction_v3_bin(&wire).unwrap();
            assert!(received.txid.is_empty());
            received.txid = compute_txid_v3(&received, &testnet()).unwrap();
            assert_eq!(received.txid, tx.txid);
            received
        };
        let mut view = BTreeMap::new();
        for (index, address, amount) in [(0, address_a, 1000), (1, address_b, 257)] {
            let outpoint = tx.inputs[index].previous_output.clone();
            view.insert(
                outpoint.clone(),
                Utxo {
                    outpoint,
                    address,
                    amount,
                    coinbase: false,
                    height: 1,
                },
            );
        }
        let eligible: BTreeSet<_> = view.keys().cloned().collect();
        let initial = format!("{view:?}");
        let mut incomplete = eligible.clone();
        incomplete.remove(&tx.inputs[1].previous_output);
        assert!(
            apply_dormant_hybrid_utxo_spend_v3(&tx, &testnet(), &mut view, &incomplete, 2).is_err()
        );
        assert_eq!(format!("{view:?}"), initial);

        let mut invalid = tx.clone();
        invalid.inputs[1].signature = tx.inputs[0].signature.clone();
        assert!(
            apply_dormant_hybrid_utxo_spend_v3(&invalid, &testnet(), &mut view, &eligible, 2)
                .is_err()
        );
        assert_eq!(format!("{view:?}"), initial);

        let collision = OutPoint {
            txid: tx.txid.clone(),
            index: 1,
        };
        let mut record = view.values().next().unwrap().clone();
        record.outpoint = collision.clone();
        view.insert(collision.clone(), record);
        let before_collision = format!("{view:?}");
        assert!(
            apply_dormant_hybrid_utxo_spend_v3(&tx, &testnet(), &mut view, &eligible, 2).is_err()
        );
        assert_eq!(format!("{view:?}"), before_collision);
        view.remove(&collision);

        let fee =
            apply_dormant_hybrid_utxo_spend_v3(&tx, &testnet(), &mut view, &eligible, 2).unwrap();
        assert_eq!(fee, 7);
        assert_eq!(view.len(), 2);
        assert_eq!(
            view.values().map(|utxo| utxo.amount).sum::<u64>() + fee,
            1257
        );
        assert!(view.values().all(|utxo| !utxo.coinbase && utxo.height == 2));
        assert!(eligible.iter().all(|outpoint| !view.contains_key(outpoint)));
        let after = format!("{view:?}");
        assert!(
            apply_dormant_hybrid_utxo_spend_v3(&tx, &testnet(), &mut view, &eligible, 2).is_err()
        );
        assert_eq!(format!("{view:?}"), after);
    }

    #[test]
    fn dormant_hybrid_conflict_replay_charges_only_the_ordered_winner() {
        use crate::types::Utxo;
        use std::collections::{BTreeMap, BTreeSet};

        let binding = testnet();
        let (mut first, a, b) = signed_tx();
        let address_a = crate::pqc::address_from_hybrid_public_key_v1(&a.public_key).unwrap();
        let address_b = crate::pqc::address_from_hybrid_public_key_v1(&b.public_key).unwrap();
        first.outputs[0].address = address_a.clone();
        first.outputs[1].address = address_b.clone();
        let mut second = first.clone();
        second.nonce += 1;
        second.fee += 4;
        second.outputs[0].amount -= 4;

        for tx in [&mut first, &mut second] {
            sign_input(tx, 0, &a, &binding);
            sign_input(tx, 1, &b, &binding);
            tx.txid = compute_txid_v3(tx, &binding).unwrap();
        }
        assert_ne!(first.txid, second.txid);

        let mut initial = BTreeMap::new();
        for (index, address, amount) in [(0, address_a, 1000), (1, address_b, 257)] {
            let outpoint = first.inputs[index].previous_output.clone();
            initial.insert(
                outpoint.clone(),
                Utxo {
                    outpoint,
                    address,
                    amount,
                    coinbase: false,
                    height: 1,
                },
            );
        }
        let eligible: BTreeSet<_> = initial.keys().cloned().collect();
        // Both independently signed candidates are valid against the same
        // prestate. Neither is invalid merely because it loses a conflict.
        validate_dormant_hybrid_utxo_spend_v3(&first, &binding, &initial, &Default::default())
            .unwrap();
        validate_dormant_hybrid_utxo_spend_v3(&second, &binding, &initial, &Default::default())
            .unwrap();

        // The ordering is supplied by the fixture, not derived from arrival
        // or a production DAG policy. Test each possible canonical winner.
        for (winner, loser, expected_fee) in [(&first, &second, 7), (&second, &first, 11)] {
            let mut view = initial.clone();
            let fee = apply_dormant_hybrid_utxo_spend_v3(winner, &binding, &mut view, &eligible, 2)
                .unwrap();
            assert_eq!(fee, expected_fee);
            let accepted = format!("{view:?}");
            assert!(
                apply_dormant_hybrid_utxo_spend_v3(loser, &binding, &mut view, &eligible, 2)
                    .is_err()
            );
            assert_eq!(format!("{view:?}"), accepted);
            assert!(
                apply_dormant_hybrid_utxo_spend_v3(winner, &binding, &mut view, &eligible, 2)
                    .is_err()
            );
            assert_eq!(format!("{view:?}"), accepted);

            assert_eq!(view.len(), 2);
            assert!(view.keys().all(|outpoint| outpoint.txid == winner.txid));
            assert_eq!(
                view.values().map(|utxo| utxo.amount).sum::<u64>() + fee,
                1257
            );
        }
    }

    #[test]
    fn dormant_hybrid_dependent_spend_requires_parent_and_conserves_value() {
        use crate::types::Utxo;
        use std::collections::{BTreeMap, BTreeSet};

        let binding = testnet();
        let (mut parent, a, b) = signed_tx();
        let address_a = crate::pqc::address_from_hybrid_public_key_v1(&a.public_key).unwrap();
        let address_b = crate::pqc::address_from_hybrid_public_key_v1(&b.public_key).unwrap();
        parent.outputs[0].address = address_a.clone();
        parent.outputs[1].address = address_b.clone();
        sign_input(&mut parent, 0, &a, &binding);
        sign_input(&mut parent, 1, &b, &binding);
        parent.txid = compute_txid_v3(&parent, &binding).unwrap();

        let mut child = parent.clone();
        child.nonce += 1;
        child.fee = 11;
        child.outputs[0].amount -= 11;
        for (index, input) in child.inputs.iter_mut().enumerate() {
            input.previous_output = OutPoint {
                txid: parent.txid.clone(),
                index: u32::try_from(index).unwrap(),
            };
        }
        sign_input(&mut child, 0, &a, &binding);
        sign_input(&mut child, 1, &b, &binding);
        child.txid = compute_txid_v3(&child, &binding).unwrap();
        assert_ne!(parent.txid, child.txid);

        let mut view = BTreeMap::new();
        for (index, address, amount) in [(0, address_a, 1000), (1, address_b, 257)] {
            let outpoint = parent.inputs[index].previous_output.clone();
            view.insert(
                outpoint.clone(),
                Utxo {
                    outpoint,
                    address,
                    amount,
                    coinbase: false,
                    height: 1,
                },
            );
        }
        let initial_eligible: BTreeSet<_> = view.keys().cloned().collect();
        let before = format!("{view:?}");
        assert!(apply_dormant_hybrid_utxo_spend_v3(
            &child,
            &binding,
            &mut view,
            &initial_eligible,
            2
        )
        .is_err());
        assert_eq!(format!("{view:?}"), before);
        let parent_fee =
            apply_dormant_hybrid_utxo_spend_v3(&parent, &binding, &mut view, &initial_eligible, 2)
                .unwrap();
        assert_eq!(parent_fee, 7);
        let after_parent = format!("{view:?}");

        // Eligibility is supplied by the isolated fixture, not derived from
        // a consensus maturity or DAG policy. Stale eligibility must fail.
        assert!(apply_dormant_hybrid_utxo_spend_v3(
            &child,
            &binding,
            &mut view,
            &initial_eligible,
            3
        )
        .is_err());
        assert_eq!(format!("{view:?}"), after_parent);
        let child_eligible: BTreeSet<_> = view.keys().cloned().collect();
        let child_fee =
            apply_dormant_hybrid_utxo_spend_v3(&child, &binding, &mut view, &child_eligible, 3)
                .unwrap();
        assert_eq!(child_fee, 11);
        assert_eq!(view.len(), 2);
        assert!(view.keys().all(|outpoint| outpoint.txid == child.txid));
        assert_eq!(
            view.values().map(|utxo| utxo.amount).sum::<u64>() + parent_fee + child_fee,
            1257
        );

        let final_state = format!("{view:?}");
        assert!(apply_dormant_hybrid_utxo_spend_v3(
            &child,
            &binding,
            &mut view,
            &child_eligible,
            3
        )
        .is_err());
        assert_eq!(format!("{view:?}"), final_state);
    }

    #[test]
    fn dormant_hybrid_reward_spend_requires_mature_finalized_eligibility() {
        use crate::{
            monetary_v3::{
                economic_maturity_reached, subsidy_atoms_for_score, PRODUCTION_CADENCE_V3,
            },
            reward_settlement_v3::{hybrid_reward_claim_fixture, settlement_outpoint_v3},
            types::Utxo,
        };
        use std::collections::{BTreeMap, BTreeSet};

        let binding = testnet();
        let owner = signer(0x21);
        let beneficiary = crate::pqc::address_from_hybrid_public_key_v1(&owner.public_key).unwrap();
        let foreign =
            ChainBindingV3::new("pulsedag-testnet-v3", [0xcd; GENESIS_HASH_BYTES_V3]).unwrap();
        let claim = hybrid_reward_claim_fixture(&beneficiary, &binding, &foreign);

        // Hypothetical authenticated reward position. The fixture supplies
        // block identity and finality; this is not a DAG finality verifier.
        let reward_score = 1;
        let subsidy = subsidy_atoms_for_score(reward_score, &PRODUCTION_CADENCE_V3).unwrap();
        let reward = settlement_outpoint_v3("pulsedag-testnet-v3", &"ab".repeat(32), &claim.txid);
        assert_ne!(reward.txid, claim.txid);
        assert_ne!(
            reward,
            settlement_outpoint_v3("pulsedag-testnet-v3", &"cd".repeat(32), &claim.txid)
        );
        let mut view = BTreeMap::from([(
            reward.clone(),
            Utxo {
                outpoint: reward.clone(),
                address: beneficiary.clone(),
                amount: subsidy,
                coinbase: true,
                height: reward_score,
            },
        )]);
        let mut spend = Transaction {
            txid: String::new(),
            version: TRANSACTION_VERSION_V3,
            inputs: vec![TxInput {
                previous_output: reward.clone(),
                public_key: owner.public_key.clone(),
                signature: String::new(),
            }],
            outputs: vec![TxOutput {
                address: beneficiary,
                amount: subsidy.checked_sub(7).unwrap(),
            }],
            fee: 7,
            nonce: 10,
        };
        sign_input(&mut spend, 0, &owner, &binding);
        spend.txid = compute_txid_v3(&spend, &binding).unwrap();

        // At 500 ms per economic position, 3,600 seconds requires 7,200
        // positions. Eligibility at the opening of a spend is derived here
        // from the preceding score and an explicit fixture finality flag.
        let eligibility = |previous_score, finalized| {
            if finalized
                && economic_maturity_reached(reward_score, previous_score, &PRODUCTION_CADENCE_V3)
                    .unwrap()
            {
                BTreeSet::from([reward.clone()])
            } else {
                BTreeSet::new()
            }
        };
        assert!(!economic_maturity_reached(reward_score, 7200, &PRODUCTION_CADENCE_V3).unwrap());
        assert!(economic_maturity_reached(reward_score, 7201, &PRODUCTION_CADENCE_V3).unwrap());
        let before = format!("{view:?}");
        for (previous_score, finalized) in [(7200, true), (7201, false)] {
            let eligible = eligibility(previous_score, finalized);
            // Fails for the intended reason: not yet eligible, not some later check.
            assert_auth_failure(
                apply_dormant_hybrid_utxo_spend_v3(
                    &spend,
                    &binding,
                    &mut view,
                    &eligible,
                    previous_score + 1,
                )
                .map(|_| ()),
                "ineligible input outpoint",
            );
            assert_eq!(format!("{view:?}"), before);
        }
        let eligible = eligibility(7201, true);
        let mut claim_spend = spend.clone();
        claim_spend.inputs[0].previous_output.txid = claim.txid;
        sign_input(&mut claim_spend, 0, &owner, &binding);
        claim_spend.txid = compute_txid_v3(&claim_spend, &binding).unwrap();
        assert_auth_failure(
            apply_dormant_hybrid_utxo_spend_v3(&claim_spend, &binding, &mut view, &eligible, 7202)
                .map(|_| ()),
            "ineligible input outpoint",
        );
        assert_eq!(format!("{view:?}"), before);
        // Even if the zero-valued claim outpoint were marked eligible, it never
        // becomes a UTXO: only the settlement outpoint carries the subsidy.
        let mut claim_eligible = eligible.clone();
        claim_eligible.insert(claim_spend.inputs[0].previous_output.clone());
        assert_auth_failure(
            apply_dormant_hybrid_utxo_spend_v3(
                &claim_spend,
                &binding,
                &mut view,
                &claim_eligible,
                7202,
            )
            .map(|_| ()),
            "missing input outpoint",
        );
        assert_eq!(format!("{view:?}"), before);

        // The signed reward spend is bound to this genesis: it does not authorize,
        // and does not apply, under another one, even with the same view.
        assert!(verify_transaction_authorization_v3(&spend, &foreign).is_err());
        assert!(
            apply_dormant_hybrid_utxo_spend_v3(&spend, &foreign, &mut view, &eligible, 7202)
                .is_err()
        );
        assert_eq!(format!("{view:?}"), before);

        let fee = apply_dormant_hybrid_utxo_spend_v3(&spend, &binding, &mut view, &eligible, 7202)
            .unwrap();
        assert_eq!(fee, 7);
        assert!(!view.contains_key(&reward));
        assert_eq!(view.len(), 1);
        let output = view.values().next().unwrap();
        assert!(!output.coinbase);
        assert_eq!(output.height, 7202);
        assert_eq!(output.amount + fee, subsidy);
        let after = format!("{view:?}");
        assert!(
            apply_dormant_hybrid_utxo_spend_v3(&spend, &binding, &mut view, &eligible, 7202)
                .is_err()
        );
        assert_eq!(format!("{view:?}"), after);
    }

    #[test]
    fn dormant_hybrid_conflict_replay_rejects_losing_descendants() {
        use crate::types::Utxo;
        use std::collections::{BTreeMap, BTreeSet};

        let binding = testnet();
        let (mut first, a, b) = signed_tx();
        let address_a = crate::pqc::address_from_hybrid_public_key_v1(&a.public_key).unwrap();
        let address_b = crate::pqc::address_from_hybrid_public_key_v1(&b.public_key).unwrap();
        first.outputs[0].address = address_a.clone();
        first.outputs[1].address = address_b.clone();
        let mut second = first.clone();
        second.nonce += 1;
        second.fee += 4;
        second.outputs[0].amount -= 4;
        let sign = |tx: &mut Transaction| {
            sign_input(tx, 0, &a, &binding);
            sign_input(tx, 1, &b, &binding);
            tx.txid = compute_txid_v3(tx, &binding).unwrap();
        };
        sign(&mut first);
        sign(&mut second);
        let descendant = |parent: &Transaction, fee: u64| {
            let mut child = parent.clone();
            child.nonce += 10;
            child.fee = fee;
            child.outputs[0].amount -= fee;
            for (index, input) in child.inputs.iter_mut().enumerate() {
                input.previous_output = OutPoint {
                    txid: parent.txid.clone(),
                    index: u32::try_from(index).unwrap(),
                };
            }
            sign(&mut child);
            child
        };
        let first_child = descendant(&first, 3);
        let second_child = descendant(&second, 5);
        let ids = [&first, &second, &first_child, &second_child]
            .into_iter()
            .map(|tx| tx.txid.as_str())
            .collect::<BTreeSet<_>>();
        assert_eq!(ids.len(), 4);

        let mut opening = BTreeMap::new();
        for (index, address, amount) in [(0, address_a, 1000), (1, address_b, 257)] {
            let outpoint = first.inputs[index].previous_output.clone();
            opening.insert(
                outpoint.clone(),
                Utxo {
                    outpoint,
                    address,
                    amount,
                    coinbase: false,
                    height: 1,
                },
            );
        }
        let opening_debug = format!("{opening:?}");
        validate_dormant_hybrid_utxo_spend_v3(&first, &binding, &opening, &Default::default())
            .unwrap();
        validate_dormant_hybrid_utxo_spend_v3(&second, &binding, &opening, &Default::default())
            .unwrap();

        // Replay each fixture-supplied branch order from the same opening view.
        // This does not derive DAG order, finality or a durable rollback.
        for (winner, loser, child, losing_child, expected_fees) in [
            (&first, &second, &first_child, &second_child, 10),
            (&second, &first, &second_child, &first_child, 16),
        ] {
            let mut view = opening.clone();
            let eligible = view.keys().cloned().collect::<BTreeSet<_>>();
            let winner_fee =
                apply_dormant_hybrid_utxo_spend_v3(winner, &binding, &mut view, &eligible, 2)
                    .unwrap();
            let accepted = format!("{view:?}");
            assert_auth_failure(
                apply_dormant_hybrid_utxo_spend_v3(loser, &binding, &mut view, &eligible, 2)
                    .map(|_| ()),
                "missing input outpoint",
            );
            assert_eq!(format!("{view:?}"), accepted);

            let eligible = view.keys().cloned().collect::<BTreeSet<_>>();
            assert_auth_failure(
                apply_dormant_hybrid_utxo_spend_v3(losing_child, &binding, &mut view, &eligible, 3)
                    .map(|_| ()),
                "ineligible input outpoint",
            );
            assert_eq!(format!("{view:?}"), accepted);
            let child_fee =
                apply_dormant_hybrid_utxo_spend_v3(child, &binding, &mut view, &eligible, 3)
                    .unwrap();
            assert_eq!(winner_fee + child_fee, expected_fees);
            assert_eq!(view.len(), 2);
            assert!(view.keys().all(|outpoint| outpoint.txid == child.txid));
            assert_eq!(
                view.values().map(|utxo| utxo.amount).sum::<u64>() + expected_fees,
                1257
            );
            assert_eq!(format!("{opening:?}"), opening_debug);
        }
    }

    #[test]
    fn transaction_without_inputs_is_refused() {
        let (mut tx, _, _) = signed_tx();
        tx.inputs.clear();
        assert_auth_failure(
            verify_transaction_authorization_v3(&tx, &testnet()),
            "at least one input",
        );
    }
}

//! Bounded PulseHash/hybrid frame verification for migration.
//! No DB writes or accepted-state token. Trusted binding, expected target and
//! resource budget must come from local consensus configuration, never the frame.

use super::{check_size, invalid, StrictEnvelope, MAX_NATIVE_V3_ENVELOPE_RESTORE_RECORD_BYTES};
use pulsedag_core::{
    block_envelope_v3::{
        validate_dormant_native_hybrid_witness_envelope_v3, BlockEnvelopeV3,
        DormantNativeHybridBodyBudgetV3,
    },
    errors::PulseError,
    pow_v3::pulsehash_cpu_study::CpuProfile,
    tx_v3::{verify_transaction_authorization_v3, ChainBindingV3},
    types::Transaction,
};
use serde::{Deserialize, Serialize};

const SCHEMA: &str = "pulsehash-hybrid-envelope-v1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictPulseHashFrame {
    schema: String,
    genesis_hash: [u8; 32],
    envelope: StrictEnvelope,
}

#[derive(Serialize)]
struct WireFrame<'a> {
    schema: &'static str,
    genesis_hash: &'a [u8; 32],
    envelope: &'a BlockEnvelopeV3,
}

// The hybrid budget counts binary records. JSON adds framing and hex expansion,
// so enforce the separate restore byte cap during serialization as well.
#[derive(Default)]
struct FrameBuffer(Vec<u8>);

impl std::io::Write for FrameBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > MAX_NATIVE_V3_ENVELOPE_RESTORE_RECORD_BYTES - self.0.len() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "PulseHash restore frame exceeds byte limit",
            ));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A verified proof/body frame, not an accepted block or monetary transition.
/// No generic Deserialize or conversion to the generic wrapper.
#[derive(Debug)]
pub struct PulseHashHybridEnvelopeFrame {
    envelope: BlockEnvelopeV3,
}

impl PulseHashHybridEnvelopeFrame {
    pub fn envelope(&self) -> &BlockEnvelopeV3 {
        &self.envelope
    }

    fn check_profile(profile: &CpuProfile, binding: &ChainBindingV3) -> Result<(), PulseError> {
        if profile.chain_id() != binding.chain_id() {
            return Err(invalid("PulseHash profile and transaction binding differ"));
        }
        Ok(())
    }

    /// Verify a local candidate before encoding it for offline recovery.
    /// The binding and expected target must come from the trusted caller.
    pub fn encode_verified(
        envelope: &BlockEnvelopeV3,
        profile: &CpuProfile,
        binding: &ChainBindingV3,
        expected_bits: u32,
        budget: DormantNativeHybridBodyBudgetV3,
    ) -> Result<Vec<u8>, PulseError> {
        Self::check_profile(profile, binding)?;
        Self::verify(envelope, profile, binding, expected_bits, budget)?;
        let frame = WireFrame {
            schema: SCHEMA,
            genesis_hash: binding.genesis_hash(),
            envelope,
        };
        let mut bytes = FrameBuffer::default();
        serde_json::to_writer(&mut bytes, &frame)
            .map_err(|error| invalid(format!("encode PulseHash frame: {error}")))?;
        Ok(bytes.0)
    }

    /// Check framing, identity, hybrid witness commitments, PulseHash and
    /// spend authorizations. Does not verify ownership against UTXOs, fees,
    /// rewards, state roots, ancestry or selected-parent derivation.
    pub fn decode_verified(
        bytes: &[u8],
        profile: &CpuProfile,
        binding: &ChainBindingV3,
        expected_bits: u32,
        budget: DormantNativeHybridBodyBudgetV3,
    ) -> Result<Self, PulseError> {
        check_size(bytes)?;
        Self::check_profile(profile, binding)?;
        let strict: StrictPulseHashFrame = serde_json::from_slice(bytes)
            .map_err(|error| invalid(format!("strict PulseHash frame: {error}")))?;
        if strict.schema != SCHEMA || &strict.genesis_hash != binding.genesis_hash() {
            return Err(invalid("unexpected PulseHash frame schema or genesis"));
        }
        let envelope = BlockEnvelopeV3 {
            chain_id: strict.envelope.chain_id,
            hash: strict.envelope.hash,
            header: strict.envelope.header,
            transactions: strict
                .envelope
                .transactions
                .into_iter()
                .map(Transaction::from)
                .collect(),
        };
        Self::verify(&envelope, profile, binding, expected_bits, budget)?;
        Ok(Self { envelope })
    }

    fn verify(
        envelope: &BlockEnvelopeV3,
        profile: &CpuProfile,
        binding: &ChainBindingV3,
        expected_bits: u32,
        budget: DormantNativeHybridBodyBudgetV3,
    ) -> Result<(), PulseError> {
        if envelope.header.height == 0 || envelope.header.state_root == "00".repeat(32) {
            return Err(invalid(
                "PulseHash restore requires a sealed non-genesis frame",
            ));
        }
        // This validator enforces body budgets before witness encoding.
        validate_dormant_native_hybrid_witness_envelope_v3(envelope, binding, budget)?;
        if !envelope
            .transactions
            .first()
            .is_some_and(|tx| tx.inputs.is_empty())
        {
            return Err(invalid(
                "PulseHash hybrid frame lacks a leading reward claim",
            ));
        }
        // Cheap invalid work must not trigger hybrid signature verification.
        profile.verify_header(&envelope.header, expected_bits)?;
        for tx in envelope.transactions.iter().skip(1) {
            verify_transaction_authorization_v3(tx, binding)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulsedag_core::{
        block_envelope_v3::inspect_dormant_native_hybrid_witness_root_v3,
        header_v3::{compute_block_hash_v3, BlockHeaderV3},
        pow::{canonical_pow_engine, PowEngine},
        pow_v3::v3_pow_preimage_bytes,
        tx_v3::TRANSACTION_VERSION_V3,
        tx_v3_bin::compute_reward_claim_id_v3_bin,
        types::TxOutput,
    };

    const CHAIN: &str = "pulsehash-hybrid-frame-test";
    const BITS: u32 = 0x207f_ffff;

    fn budget() -> DormantNativeHybridBodyBudgetV3 {
        DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS
    }

    fn fixture() -> (CpuProfile, ChainBindingV3, BlockEnvelopeV3) {
        let profile = CpuProfile::new(CHAIN).unwrap();
        let binding = ChainBindingV3::new(CHAIN, [0x11; 32]).unwrap();
        let mut claim = Transaction {
            txid: String::new(),
            version: TRANSACTION_VERSION_V3,
            inputs: vec![],
            outputs: vec![TxOutput {
                address: pulsedag_core::pqc::pq_address_from_commitment_v1(&[0x22; 32]),
                amount: 0,
            }],
            fee: 0,
            nonce: 1,
        };
        claim.txid = compute_reward_claim_id_v3_bin(&claim, &binding).unwrap();
        let transactions = vec![claim];
        let mut header = BlockHeaderV3 {
            version: 3,
            parents: vec!["11".repeat(32)],
            timestamp_ns: 1_800_000_000_500_000_000,
            difficulty: BITS,
            nonce: 0,
            merkle_root: inspect_dormant_native_hybrid_witness_root_v3(
                &transactions,
                &binding,
                budget(),
            )
            .unwrap(),
            state_root: "33".repeat(32),
            blue_score: 1,
            height: 1,
        };
        header.nonce = (0..4096)
            .find(|nonce| {
                header.nonce = *nonce;
                profile.verify_header(&header, BITS).is_ok()
            })
            .unwrap();
        let envelope = BlockEnvelopeV3 {
            chain_id: CHAIN.into(),
            hash: compute_block_hash_v3(&header, CHAIN).unwrap(),
            header,
            transactions,
        };
        (profile, binding, envelope)
    }

    fn encoded(envelope: &BlockEnvelopeV3) -> Vec<u8> {
        let genesis_hash = [0x11_u8; 32];
        serde_json::to_vec(&serde_json::json!({
            "schema": SCHEMA,
            "genesis_hash": genesis_hash,
            "envelope": envelope
        }))
        .unwrap()
    }

    #[test]
    fn pulsehash_frame_encoder_enforces_json_byte_limit() {
        use std::io::Write;

        let mut bytes = FrameBuffer::default();
        let limit = MAX_NATIVE_V3_ENVELOPE_RESTORE_RECORD_BYTES;
        bytes.write_all(&vec![0; limit - 1]).unwrap();
        assert!(bytes.write_all(&[1, 2]).is_err());
        assert_eq!(bytes.0.len(), limit - 1);
        bytes.write_all(&[1]).unwrap();
        assert_eq!(bytes.0.len(), limit);
        assert!(bytes.write_all(&[2]).is_err());
    }

    #[test]
    fn pulsehash_frame_checks_identity_commitments_and_bounds() {
        let (profile, binding, envelope) = fixture();
        let encode = PulseHashHybridEnvelopeFrame::encode_verified;
        let raw = encode(&envelope, &profile, &binding, BITS, budget()).unwrap();
        let frame =
            PulseHashHybridEnvelopeFrame::decode_verified(&raw, &profile, &binding, BITS, budget())
                .unwrap();
        assert_eq!(frame.envelope().hash, envelope.hash);
        for bits in [0, 0x1f7f_ffff] {
            assert!(encode(&envelope, &profile, &binding, bits, budget()).is_err());
            assert!(PulseHashHybridEnvelopeFrame::decode_verified(
                &raw,
                &profile,
                &binding,
                bits,
                budget(),
            )
            .is_err());
        }
        let foreign = ChainBindingV3::new(CHAIN, [0x44; 32]).unwrap();
        assert!(PulseHashHybridEnvelopeFrame::decode_verified(
            &raw,
            &profile,
            &foreign,
            BITS,
            budget(),
        )
        .is_err());
        assert!(encode(&envelope, &profile, &foreign, BITS, budget()).is_err());
        let other_profile = CpuProfile::new("other-frame-chain").unwrap();
        assert!(encode(&envelope, &other_profile, &binding, BITS, budget()).is_err());
        assert!(PulseHashHybridEnvelopeFrame::decode_verified(
            &raw,
            &other_profile,
            &binding,
            BITS,
            budget(),
        )
        .is_err());
        let mut limited = budget();
        limited.max_transactions = 0;
        assert!(encode(&envelope, &profile, &binding, BITS, limited).is_err());
        assert!(PulseHashHybridEnvelopeFrame::decode_verified(
            &raw, &profile, &binding, BITS, limited,
        )
        .is_err());
        for mutation in 0..4 {
            let mut value: serde_json::Value = serde_json::from_slice(&raw).unwrap();
            match mutation {
                0 => value["schema"] = serde_json::json!("native-v3"),
                1 => value["envelope"]["hash"] = serde_json::json!("ff".repeat(32)),
                2 => value["envelope"]["transactions"][0]["future"] = serde_json::json!(true),
                _ => value["envelope"]["transactions"][0]["nonce"] = serde_json::json!(99),
            }
            assert!(PulseHashHybridEnvelopeFrame::decode_verified(
                &serde_json::to_vec(&value).unwrap(),
                &profile,
                &binding,
                BITS,
                budget(),
            )
            .is_err());
        }
        assert!(PulseHashHybridEnvelopeFrame::decode_verified(
            &vec![b' '; super::super::MAX_NATIVE_V3_ENVELOPE_RESTORE_RECORD_BYTES + 1],
            &profile,
            &binding,
            BITS,
            budget(),
        )
        .is_err());
    }

    #[test]
    fn pulsehash_frame_rejects_old_work_without_fallback() {
        let (profile, binding, mut envelope) = fixture();
        envelope.header.nonce = (0..4096)
            .find(|nonce| {
                envelope.header.nonce = *nonce;
                canonical_pow_engine()
                    .evaluate_pre_pow_bytes_with_nonce(
                        &v3_pow_preimage_bytes(&envelope.header, CHAIN).unwrap(),
                        *nonce,
                        envelope.header.difficulty,
                    )
                    .accepted
                    && profile.verify_header(&envelope.header, BITS).is_err()
            })
            .unwrap();
        envelope.hash = compute_block_hash_v3(&envelope.header, CHAIN).unwrap();
        let encode = PulseHashHybridEnvelopeFrame::encode_verified;
        assert!(encode(&envelope, &profile, &binding, BITS, budget()).is_err());
        assert!(PulseHashHybridEnvelopeFrame::decode_verified(
            &encoded(&envelope),
            &profile,
            &binding,
            BITS,
            budget(),
        )
        .is_err());
    }

    #[test]
    fn pulsehash_frame_rejects_structural_but_unauthorized_spend() {
        use pulsedag_core::{
            encode_hybrid_public_key_v1, encode_hybrid_signature_v1,
            tx_v3::compute_txid_v3,
            types::{OutPoint, TxInput},
        };

        let (profile, binding, mut envelope) = fixture();
        let mut spend = Transaction {
            txid: String::new(),
            version: TRANSACTION_VERSION_V3,
            inputs: vec![TxInput {
                previous_output: OutPoint {
                    txid: "55".repeat(32),
                    index: 0,
                },
                public_key: encode_hybrid_public_key_v1(&[0x11; 32], &[0x22; 1952]).unwrap(),
                signature: encode_hybrid_signature_v1(&[0x33; 64], &[0x44; 3309]).unwrap(),
            }],
            outputs: vec![TxOutput {
                address: pulsedag_core::pqc::pq_address_from_commitment_v1(&[0x66; 32]),
                amount: 1,
            }],
            fee: 0,
            nonce: 1,
        };
        spend.txid = compute_txid_v3(&spend, &binding).unwrap();
        envelope.transactions.push(spend);
        envelope.header.merkle_root = inspect_dormant_native_hybrid_witness_root_v3(
            &envelope.transactions,
            &binding,
            budget(),
        )
        .unwrap();
        envelope.header.nonce = (0..4096)
            .find(|nonce| {
                envelope.header.nonce = *nonce;
                profile.verify_header(&envelope.header, BITS).is_ok()
            })
            .unwrap();
        envelope.hash = compute_block_hash_v3(&envelope.header, CHAIN).unwrap();
        validate_dormant_native_hybrid_witness_envelope_v3(&envelope, &binding, budget()).unwrap();
        profile.verify_header(&envelope.header, BITS).unwrap();
        let encode = PulseHashHybridEnvelopeFrame::encode_verified;
        assert!(encode(&envelope, &profile, &binding, BITS, budget()).is_err());
        assert!(PulseHashHybridEnvelopeFrame::decode_verified(
            &encoded(&envelope),
            &profile,
            &binding,
            BITS,
            budget(),
        )
        .is_err());
    }
}

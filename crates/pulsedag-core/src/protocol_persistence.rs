use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    monetary_v3::{
        monetary_cadence_fingerprint_v3, monetary_policy_fingerprint_v3, MonetaryCadenceSegment,
        MONETARY_POLICY_FINGERPRINT_V3, PRODUCTION_CADENCE_FINGERPRINT_V3, PRODUCTION_CADENCE_V3,
    },
    ordering_v2::GHOSTDAG_V1_ORDERING_VERSION,
    protocol::{ProtocolActivationIdentity, ProtocolConsensusMode, BLOCK_HEADER_VERSION_V1},
    reward_settlement_v3::REWARD_FINALITY_POLICY_VERSION_V3,
    state::ChainState,
    tx::TRANSACTION_VERSION_V1,
};

pub const PROTOCOL_ACTIVATION_RECORD_SCHEMA_VERSION: u32 = 1;
pub const PROTOCOL_MONETARY_ACTIVATION_RECORD_SCHEMA_VERSION: u32 = 2;
pub const PROTOCOL_MONETARY_BINDING_DOMAIN_V2: &[u8] = b"PulseDAG:protocol-monetary-activation:v2";

/// Versioned persistence envelope for the protocol activation identity.
///
/// This record is intentionally independent from RocksDB/snapshot I/O. It gives
/// storage, snapshots and other persistence surfaces one canonical object to
/// serialize and verify before any activated state is published or replayed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProtocolActivationRecordV1 {
    pub schema_version: u32,
    pub identity: ProtocolActivationIdentity,
    pub fingerprint: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolRestoreIdentityGate {
    LegacySchema1Compatibility,
    VerifiedRecordV1,
}

impl ProtocolRestoreIdentityGate {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LegacySchema1Compatibility => "legacy_schema1_compatibility",
            Self::VerifiedRecordV1 => "verified_record_v1",
        }
    }
}

impl ProtocolActivationRecordV1 {
    pub fn from_identity(identity: ProtocolActivationIdentity) -> Result<Self, String> {
        identity.validate()?;
        let fingerprint = identity.fingerprint()?;
        Ok(Self {
            schema_version: PROTOCOL_ACTIVATION_RECORD_SCHEMA_VERSION,
            identity,
            fingerprint,
        })
    }

    pub fn legacy_from_state(state: &ChainState) -> Result<Self, String> {
        Self::from_identity(ProtocolActivationIdentity::legacy_from_state(state))
    }

    /// Validate the record without comparing it to a caller expectation.
    /// Corrupt schema, identity or fingerprint data fails closed.
    pub fn validate_internal(&self) -> Result<(), String> {
        if self.schema_version != PROTOCOL_ACTIVATION_RECORD_SCHEMA_VERSION {
            return Err(format!(
                "unsupported protocol activation record schema version {}; expected {}",
                self.schema_version, PROTOCOL_ACTIVATION_RECORD_SCHEMA_VERSION
            ));
        }
        self.identity.validate()?;
        let computed = self.identity.fingerprint()?;
        if self.fingerprint != computed {
            return Err(format!(
                "protocol activation fingerprint mismatch: stored {}, computed {}",
                self.fingerprint, computed
            ));
        }
        Ok(())
    }

    /// Require an exact activation identity match before persisted state can be
    /// consumed. This deliberately rejects mixed chain, genesis, tx/header,
    /// consensus-mode or ordering identities rather than normalizing them.
    pub fn verify_expected(&self, expected: &ProtocolActivationIdentity) -> Result<(), String> {
        self.validate_internal()?;
        expected.validate()?;
        if &self.identity != expected {
            return Err(
                "persisted protocol activation identity does not match expected identity".into(),
            );
        }
        let expected_fingerprint = expected.fingerprint()?;
        if self.fingerprint != expected_fingerprint {
            return Err(format!(
                "persisted protocol activation fingerprint {} does not match expected {}",
                self.fingerprint, expected_fingerprint
            ));
        }
        Ok(())
    }
}

fn encode_monetary_binding_field(out: &mut Vec<u8>, value: &[u8]) {
    let len = u32::try_from(value.len()).expect("protocol monetary binding field exceeds u32::MAX");
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(value);
}

/// v3 persistence identity that binds the existing protocol identity, the
/// frozen economic policy, the exact consensus cadence schedule, and the
/// reward-finality policy version that governs spendability.
///
/// The cadence table is persisted, not merely its digest, so restore can
/// recompute the digest and fail closed on schedule substitution. Finality is
/// an explicit activation input and is never inferred from a placeholder.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProtocolMonetaryActivationRecordV2 {
    pub schema_version: u32,
    pub identity: ProtocolActivationIdentity,
    pub protocol_fingerprint: String,
    pub monetary_policy_fingerprint: String,
    pub monetary_cadence_segments: Vec<MonetaryCadenceSegment>,
    pub monetary_cadence_fingerprint: String,
    pub reward_finality_policy_version: String,
    pub binding_fingerprint: String,
}

impl ProtocolMonetaryActivationRecordV2 {
    pub fn from_identity_and_cadence(
        identity: ProtocolActivationIdentity,
        cadence_segments: &[MonetaryCadenceSegment],
        reward_finality_policy_version: &str,
    ) -> Result<Self, String> {
        identity.validate()?;
        if reward_finality_policy_version.trim().is_empty() {
            return Err("reward finality policy version must not be empty".into());
        }
        let protocol_fingerprint = identity.fingerprint()?;
        let monetary_policy_fingerprint = monetary_policy_fingerprint_v3();
        let monetary_cadence_fingerprint =
            monetary_cadence_fingerprint_v3(cadence_segments).map_err(|error| error.to_string())?;
        let binding_fingerprint = Self::compute_binding_fingerprint(
            &protocol_fingerprint,
            &monetary_policy_fingerprint,
            &monetary_cadence_fingerprint,
            reward_finality_policy_version,
        );
        Ok(Self {
            schema_version: PROTOCOL_MONETARY_ACTIVATION_RECORD_SCHEMA_VERSION,
            identity,
            protocol_fingerprint,
            monetary_policy_fingerprint,
            monetary_cadence_segments: cadence_segments.to_vec(),
            monetary_cadence_fingerprint,
            reward_finality_policy_version: reward_finality_policy_version.to_string(),
            binding_fingerprint,
        })
    }

    fn validate_production_v3_protocol_identity(
        identity: &ProtocolActivationIdentity,
    ) -> Result<(), String> {
        identity.validate()?;
        let canonical = ProtocolActivationIdentity::activated_v2(
            identity.chain_id.clone(),
            identity.genesis_hash.clone(),
            GHOSTDAG_V1_ORDERING_VERSION,
        );
        if identity != &canonical {
            return Err(
                "production v3 protocol identity must use the canonical activated-v2 transaction/header/consensus/ordering tuple"
                    .into(),
            );
        }
        Ok(())
    }

    /// Construct the canonical v1.0.0 production monetary sidecar contract for protocol v3.
    ///
    /// This helper deliberately leaves chain ID and genesis identity as explicit
    /// caller inputs for #1049, while requiring every other protocol field to
    /// match the canonical activated-v2 production tuple.
    pub fn from_production_v3_identity(
        identity: ProtocolActivationIdentity,
    ) -> Result<Self, String> {
        Self::validate_production_v3_protocol_identity(&identity)?;
        let record = Self::from_identity_and_cadence(
            identity,
            &PRODUCTION_CADENCE_V3,
            REWARD_FINALITY_POLICY_VERSION_V3,
        )?;
        record.verify_production_v3(&record.identity)?;
        Ok(record)
    }

    /// Require an activation record to match the canonical v3.0.0 production
    /// protocol + monetary contract.
    pub fn verify_production_v3(
        &self,
        expected: &ProtocolActivationIdentity,
    ) -> Result<(), String> {
        Self::validate_production_v3_protocol_identity(expected)?;
        self.verify_expected(
            expected,
            &PRODUCTION_CADENCE_V3,
            REWARD_FINALITY_POLICY_VERSION_V3,
        )?;
        if self.monetary_cadence_fingerprint != PRODUCTION_CADENCE_FINGERPRINT_V3 {
            return Err("production v3 monetary cadence fingerprint mismatch".into());
        }
        Ok(())
    }

    fn compute_binding_fingerprint(
        protocol_fingerprint: &str,
        monetary_policy_fingerprint: &str,
        monetary_cadence_fingerprint: &str,
        reward_finality_policy_version: &str,
    ) -> String {
        let mut bytes = Vec::with_capacity(352);
        encode_monetary_binding_field(&mut bytes, PROTOCOL_MONETARY_BINDING_DOMAIN_V2);
        encode_monetary_binding_field(&mut bytes, protocol_fingerprint.as_bytes());
        encode_monetary_binding_field(&mut bytes, monetary_policy_fingerprint.as_bytes());
        encode_monetary_binding_field(&mut bytes, monetary_cadence_fingerprint.as_bytes());
        encode_monetary_binding_field(&mut bytes, reward_finality_policy_version.as_bytes());
        hex::encode(Sha256::digest(bytes))
    }

    pub fn validate_internal(&self) -> Result<(), String> {
        if self.schema_version != PROTOCOL_MONETARY_ACTIVATION_RECORD_SCHEMA_VERSION {
            return Err(format!(
                "unsupported protocol monetary activation record schema version {}; expected {}",
                self.schema_version, PROTOCOL_MONETARY_ACTIVATION_RECORD_SCHEMA_VERSION
            ));
        }
        self.identity.validate()?;
        let expected_protocol = self.identity.fingerprint()?;
        if self.protocol_fingerprint != expected_protocol {
            return Err("protocol fingerprint mismatch in monetary activation record".into());
        }
        if self.monetary_policy_fingerprint != MONETARY_POLICY_FINGERPRINT_V3
            || self.monetary_policy_fingerprint != monetary_policy_fingerprint_v3()
        {
            return Err("monetary policy fingerprint mismatch in activation record".into());
        }
        let expected_cadence = monetary_cadence_fingerprint_v3(&self.monetary_cadence_segments)
            .map_err(|error| error.to_string())?;
        if self.monetary_cadence_fingerprint != expected_cadence {
            return Err("monetary cadence fingerprint mismatch in activation record".into());
        }
        if self.reward_finality_policy_version.trim().is_empty() {
            return Err("reward finality policy version missing from activation record".into());
        }
        let expected_binding = Self::compute_binding_fingerprint(
            &self.protocol_fingerprint,
            &self.monetary_policy_fingerprint,
            &self.monetary_cadence_fingerprint,
            &self.reward_finality_policy_version,
        );
        if self.binding_fingerprint != expected_binding {
            return Err("protocol/monetary/cadence/finality binding fingerprint mismatch".into());
        }
        Ok(())
    }

    pub fn verify_expected(
        &self,
        expected: &ProtocolActivationIdentity,
        expected_cadence: &[MonetaryCadenceSegment],
        expected_reward_finality_policy_version: &str,
    ) -> Result<(), String> {
        self.validate_internal()?;
        expected.validate()?;
        if &self.identity != expected {
            return Err(
                "persisted protocol monetary activation identity does not match expected identity"
                    .into(),
            );
        }
        if expected_reward_finality_policy_version.trim().is_empty() {
            return Err("expected reward finality policy version must not be empty".into());
        }
        let expected_cadence_fingerprint =
            monetary_cadence_fingerprint_v3(expected_cadence).map_err(|error| error.to_string())?;
        if self.monetary_cadence_fingerprint != expected_cadence_fingerprint
            || self.monetary_cadence_segments != expected_cadence
        {
            return Err(
                "persisted protocol monetary cadence does not match expected cadence".into(),
            );
        }
        if self.reward_finality_policy_version != expected_reward_finality_policy_version {
            return Err(
                "persisted reward finality policy does not match expected finality policy".into(),
            );
        }
        Ok(())
    }
}

/// Classify whether persisted state is safe to restore under an explicit
/// protocol expectation. A missing activation record is tolerated only for
/// historical v1 identities; activated or mixed identities fail closed.
pub fn verify_protocol_restore_identity(
    record: Option<&ProtocolActivationRecordV1>,
    expected: &ProtocolActivationIdentity,
) -> Result<ProtocolRestoreIdentityGate, String> {
    expected.validate()?;

    if let Some(record) = record {
        record.verify_expected(expected)?;
        return Ok(ProtocolRestoreIdentityGate::VerifiedRecordV1);
    }

    let legacy_compatible = expected.transaction_protocol_version == TRANSACTION_VERSION_V1
        && expected.block_header_protocol_version == BLOCK_HEADER_VERSION_V1
        && matches!(
            expected.consensus_mode,
            ProtocolConsensusMode::Legacy | ProtocolConsensusMode::GhostdagDev
        );

    if legacy_compatible {
        Ok(ProtocolRestoreIdentityGate::LegacySchema1Compatibility)
    } else {
        Err(
            "protocol activation record missing for non-legacy restore expectation; refusing fallback"
                .into(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        genesis::init_chain_state,
        ordering_v2::GHOSTDAG_V1_ORDERING_VERSION,
        protocol::{ProtocolConsensusMode, BLOCK_HEADER_VERSION_V2},
    };

    #[test]
    fn legacy_record_is_derived_from_current_state_identity() {
        let state = init_chain_state("pulsedag-testnet".to_string());
        let record = ProtocolActivationRecordV1::legacy_from_state(&state).unwrap();
        let expected = ProtocolActivationIdentity::legacy_from_state(&state);

        assert_eq!(
            record.schema_version,
            PROTOCOL_ACTIVATION_RECORD_SCHEMA_VERSION
        );
        assert_eq!(record.identity, expected);
        assert_eq!(record.fingerprint, expected.fingerprint().unwrap());
        assert!(record.verify_expected(&expected).is_ok());
    }

    #[test]
    fn activated_v2_record_preserves_release_identity_exactly() {
        let expected = ProtocolActivationIdentity::activated_v2(
            "pulsedag-testnet-v2",
            "genesis-v2",
            GHOSTDAG_V1_ORDERING_VERSION,
        );
        let record = ProtocolActivationRecordV1::from_identity(expected.clone()).unwrap();

        assert_eq!(
            record.identity.consensus_mode,
            ProtocolConsensusMode::GhostdagV1
        );
        assert_eq!(
            record.identity.block_header_protocol_version,
            BLOCK_HEADER_VERSION_V2
        );
        assert!(record.verify_expected(&expected).is_ok());
    }

    #[test]
    fn corrupted_fingerprint_fails_closed() {
        let state = init_chain_state("pulsedag-testnet".to_string());
        let mut record = ProtocolActivationRecordV1::legacy_from_state(&state).unwrap();
        record.fingerprint = "00".repeat(32);

        assert!(record.validate_internal().is_err());
    }

    #[test]
    fn unsupported_record_schema_fails_closed() {
        let state = init_chain_state("pulsedag-testnet".to_string());
        let mut record = ProtocolActivationRecordV1::legacy_from_state(&state).unwrap();
        record.schema_version += 1;

        assert!(record.validate_internal().is_err());
    }

    #[test]
    fn every_identity_mismatch_is_rejected() {
        let base = ProtocolActivationIdentity::activated_v2(
            "pulsedag-testnet-v2",
            "genesis-v2",
            GHOSTDAG_V1_ORDERING_VERSION,
        );
        let record = ProtocolActivationRecordV1::from_identity(base.clone()).unwrap();

        let mut variants = Vec::new();

        let mut value = base.clone();
        value.chain_id.push_str("-other");
        variants.push(value);

        let mut value = base.clone();
        value.genesis_hash.push_str("-other");
        variants.push(value);

        let mut value = base.clone();
        value.transaction_protocol_version += 1;
        variants.push(value);

        let mut value = base.clone();
        value.block_header_protocol_version += 1;
        variants.push(value);

        let mut value = base.clone();
        value.consensus_mode = ProtocolConsensusMode::Legacy;
        variants.push(value);

        let mut value = base;
        value.dag_ordering_version.push_str("-other");
        variants.push(value);

        for variant in variants {
            assert!(record.verify_expected(&variant).is_err());
        }
    }

    #[test]
    fn missing_record_is_allowed_only_for_explicit_legacy_identity() {
        let state = init_chain_state("pulsedag-testnet".to_string());
        let expected = ProtocolActivationIdentity::legacy_from_state(&state);

        assert_eq!(
            verify_protocol_restore_identity(None, &expected).unwrap(),
            ProtocolRestoreIdentityGate::LegacySchema1Compatibility
        );
    }

    #[test]
    fn missing_record_is_rejected_for_activated_v2_identity() {
        let expected = ProtocolActivationIdentity::activated_v2(
            "pulsedag-testnet-v2",
            "genesis-v2",
            GHOSTDAG_V1_ORDERING_VERSION,
        );

        assert!(verify_protocol_restore_identity(None, &expected).is_err());
    }

    #[test]
    fn missing_record_is_rejected_for_mixed_nonlegacy_identity() {
        let state = init_chain_state("pulsedag-testnet".to_string());
        let mut expected = ProtocolActivationIdentity::legacy_from_state(&state);
        expected.block_header_protocol_version = BLOCK_HEADER_VERSION_V2;

        assert!(verify_protocol_restore_identity(None, &expected).is_err());
    }

    #[test]
    fn present_record_requires_exact_identity_and_reports_verified_gate() {
        let expected = ProtocolActivationIdentity::activated_v2(
            "pulsedag-testnet-v2",
            "genesis-v2",
            GHOSTDAG_V1_ORDERING_VERSION,
        );
        let record = ProtocolActivationRecordV1::from_identity(expected.clone()).unwrap();

        assert_eq!(
            verify_protocol_restore_identity(Some(&record), &expected).unwrap(),
            ProtocolRestoreIdentityGate::VerifiedRecordV1
        );

        let mut wrong = expected;
        wrong.chain_id.push_str("-other");
        assert!(verify_protocol_restore_identity(Some(&record), &wrong).is_err());
    }

    #[test]
    fn restore_gate_labels_are_stable() {
        assert_eq!(
            ProtocolRestoreIdentityGate::LegacySchema1Compatibility.as_str(),
            "legacy_schema1_compatibility"
        );
        assert_eq!(
            ProtocolRestoreIdentityGate::VerifiedRecordV1.as_str(),
            "verified_record_v1"
        );
    }

    const MONETARY_TEST_CADENCE: [MonetaryCadenceSegment; 1] = [MonetaryCadenceSegment {
        activation_score: 0,
        target_interval_ns: 1_000_000_000,
    }];
    const MONETARY_TEST_FINALITY: &str = "reward-finality-test-v1";

    #[test]
    fn monetary_record_binds_protocol_policy_and_exact_cadence() {
        let expected = ProtocolActivationIdentity::activated_v2(
            "pulsedag-v3-mainnet-candidate",
            "genesis-v3",
            GHOSTDAG_V1_ORDERING_VERSION,
        );
        let record = ProtocolMonetaryActivationRecordV2::from_identity_and_cadence(
            expected.clone(),
            &MONETARY_TEST_CADENCE,
            MONETARY_TEST_FINALITY,
        )
        .unwrap();

        assert_eq!(
            record.schema_version,
            PROTOCOL_MONETARY_ACTIVATION_RECORD_SCHEMA_VERSION
        );
        assert_eq!(
            record.monetary_policy_fingerprint,
            MONETARY_POLICY_FINGERPRINT_V3
        );
        assert_eq!(record.protocol_fingerprint, expected.fingerprint().unwrap());
        assert_eq!(record.monetary_cadence_segments, MONETARY_TEST_CADENCE);
        assert_eq!(
            record.monetary_cadence_fingerprint,
            monetary_cadence_fingerprint_v3(&MONETARY_TEST_CADENCE).unwrap()
        );
        assert!(record.validate_internal().is_ok());
        assert!(record
            .verify_expected(&expected, &MONETARY_TEST_CADENCE, MONETARY_TEST_FINALITY)
            .is_ok());
    }

    #[test]
    fn production_v3_record_binds_frozen_cadence_and_reward_finality() {
        let expected = ProtocolActivationIdentity::activated_v2(
            "pulsedag-v3-production-candidate",
            "genesis-v3-production-candidate",
            GHOSTDAG_V1_ORDERING_VERSION,
        );
        let record =
            ProtocolMonetaryActivationRecordV2::from_production_v3_identity(expected.clone())
                .unwrap();

        assert_eq!(record.monetary_cadence_segments, PRODUCTION_CADENCE_V3);
        assert_eq!(
            record.monetary_cadence_fingerprint,
            PRODUCTION_CADENCE_FINGERPRINT_V3
        );
        assert_eq!(
            record.reward_finality_policy_version,
            REWARD_FINALITY_POLICY_VERSION_V3
        );
        record.verify_production_v3(&expected).unwrap();

        let alternate = ProtocolMonetaryActivationRecordV2::from_identity_and_cadence(
            expected.clone(),
            &MONETARY_TEST_CADENCE,
            REWARD_FINALITY_POLICY_VERSION_V3,
        )
        .unwrap();
        assert!(alternate.verify_production_v3(&expected).is_err());

        let wrong_finality = ProtocolMonetaryActivationRecordV2::from_identity_and_cadence(
            expected.clone(),
            &PRODUCTION_CADENCE_V3,
            MONETARY_TEST_FINALITY,
        )
        .unwrap();
        assert!(wrong_finality.verify_production_v3(&expected).is_err());

        let other_identity = ProtocolActivationIdentity::activated_v2(
            "pulsedag-v3-production-other",
            "genesis-v3-production-other",
            GHOSTDAG_V1_ORDERING_VERSION,
        );
        assert!(record.verify_production_v3(&other_identity).is_err());

        let non_activated = ProtocolActivationIdentity {
            chain_id: expected.chain_id.clone(),
            genesis_hash: expected.genesis_hash.clone(),
            transaction_protocol_version: TRANSACTION_VERSION_V1,
            block_header_protocol_version: BLOCK_HEADER_VERSION_V1,
            consensus_mode: ProtocolConsensusMode::Legacy,
            dag_ordering_version: GHOSTDAG_V1_ORDERING_VERSION.to_string(),
        };
        assert!(
            ProtocolMonetaryActivationRecordV2::from_production_v3_identity(non_activated.clone())
                .is_err()
        );

        let non_activated_record = ProtocolMonetaryActivationRecordV2::from_identity_and_cadence(
            non_activated.clone(),
            &PRODUCTION_CADENCE_V3,
            REWARD_FINALITY_POLICY_VERSION_V3,
        )
        .unwrap();
        assert!(non_activated_record
            .verify_production_v3(&non_activated)
            .is_err());

        let wrong_ordering = ProtocolActivationIdentity::activated_v2(
            expected.chain_id.clone(),
            expected.genesis_hash.clone(),
            "not-production-ordering",
        );
        assert!(
            ProtocolMonetaryActivationRecordV2::from_production_v3_identity(wrong_ordering)
                .is_err()
        );
    }

    #[test]
    fn monetary_record_fails_closed_on_policy_cadence_or_binding_drift() {
        let expected = ProtocolActivationIdentity::activated_v2(
            "pulsedag-v3-mainnet-candidate",
            "genesis-v3",
            GHOSTDAG_V1_ORDERING_VERSION,
        );

        let mut wrong_policy = ProtocolMonetaryActivationRecordV2::from_identity_and_cadence(
            expected.clone(),
            &MONETARY_TEST_CADENCE,
            MONETARY_TEST_FINALITY,
        )
        .unwrap();
        wrong_policy.monetary_policy_fingerprint = "00".repeat(32);
        assert!(wrong_policy.validate_internal().is_err());

        let mut wrong_cadence = ProtocolMonetaryActivationRecordV2::from_identity_and_cadence(
            expected.clone(),
            &MONETARY_TEST_CADENCE,
            MONETARY_TEST_FINALITY,
        )
        .unwrap();
        wrong_cadence.monetary_cadence_segments[0].target_interval_ns = 500_000_000;
        assert!(wrong_cadence.validate_internal().is_err());

        let alternate_cadence = [MonetaryCadenceSegment {
            activation_score: 0,
            target_interval_ns: 500_000_000,
        }];
        let record = ProtocolMonetaryActivationRecordV2::from_identity_and_cadence(
            expected.clone(),
            &MONETARY_TEST_CADENCE,
            MONETARY_TEST_FINALITY,
        )
        .unwrap();
        assert!(record
            .verify_expected(&expected, &alternate_cadence, MONETARY_TEST_FINALITY)
            .is_err());

        assert!(record
            .verify_expected(
                &expected,
                &MONETARY_TEST_CADENCE,
                "reward-finality-other-v1",
            )
            .is_err());

        let mut wrong_binding = ProtocolMonetaryActivationRecordV2::from_identity_and_cadence(
            expected,
            &MONETARY_TEST_CADENCE,
            MONETARY_TEST_FINALITY,
        )
        .unwrap();
        wrong_binding.binding_fingerprint = "11".repeat(32);
        assert!(wrong_binding.validate_internal().is_err());
    }
}

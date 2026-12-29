use pulsedag_core::{
    errors::PulseError, verify_protocol_restore_identity, MonetaryCadenceSegment,
    ProtocolActivationIdentity, ProtocolActivationRecordV1, ProtocolConsensusMode,
    ProtocolMonetaryActivationRecordV2, ProtocolRestoreIdentityGate,
};
use rocksdb::WriteBatch;

use super::{Storage, CHAIN_STATE_KEY};

pub const PROTOCOL_ACTIVATION_STORAGE_KEY: &[u8] = b"protocol_activation_record_v1";
pub const PROTOCOL_MONETARY_ACTIVATION_STORAGE_KEY: &[u8] =
    b"protocol_monetary_activation_record_v2";

fn storage_error(message: impl Into<String>) -> PulseError {
    PulseError::StorageError(message.into())
}

pub(crate) fn canonical_current_legacy_identity_from_state(
    state: &pulsedag_core::ChainState,
) -> Result<ProtocolActivationIdentity, PulseError> {
    let observed = ProtocolActivationIdentity::legacy_from_state(state);
    let canonical = ProtocolActivationIdentity::legacy_default_for_chain(
        state.chain_id.clone(),
        state.dag.genesis_hash.clone(),
    );
    if observed == canonical {
        return Ok(canonical);
    }

    let mut historical_runtime = canonical.clone();
    historical_runtime.dag_ordering_version = "legacy".to_string();
    if observed == historical_runtime {
        return Ok(canonical);
    }

    Err(storage_error(
        "unsupported current-legacy DAG ordering identity; refusing protocol normalization",
    ))
}

impl Storage {
    /// Read and internally validate the persisted protocol-activation sidecar.
    /// Invalid JSON, record schema, identity shape or fingerprint fails closed.
    pub fn protocol_activation_record(
        &self,
    ) -> Result<Option<ProtocolActivationRecordV1>, PulseError> {
        let meta_cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| storage_error("missing cf meta"))?;
        let Some(bytes) = self
            .db
            .get_cf(&meta_cf, PROTOCOL_ACTIVATION_STORAGE_KEY)
            .map_err(|error| storage_error(error.to_string()))?
        else {
            return Ok(None);
        };

        let record: ProtocolActivationRecordV1 =
            serde_json::from_slice(&bytes).map_err(|error| storage_error(error.to_string()))?;
        record.validate_internal().map_err(storage_error)?;
        Ok(Some(record))
    }

    /// Read and internally validate the v3 monetary-activation sidecar.
    ///
    /// This record is additive to the existing v1 protocol sidecar. Keeping
    /// the two records separate preserves historical restore compatibility
    /// while allowing v3 restore to require the exact policy + cadence binding.
    pub fn protocol_monetary_activation_record(
        &self,
    ) -> Result<Option<ProtocolMonetaryActivationRecordV2>, PulseError> {
        let meta_cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| storage_error("missing cf meta"))?;
        let Some(bytes) = self
            .db
            .get_cf(&meta_cf, PROTOCOL_MONETARY_ACTIVATION_STORAGE_KEY)
            .map_err(|error| storage_error(error.to_string()))?
        else {
            return Ok(None);
        };

        let record: ProtocolMonetaryActivationRecordV2 =
            serde_json::from_slice(&bytes).map_err(|error| storage_error(error.to_string()))?;
        record.validate_internal().map_err(storage_error)?;
        Ok(Some(record))
    }

    /// Verify a persisted v3 monetary identity. There is deliberately no
    /// legacy fallback: a v3 restore without this exact sidecar fails closed.
    pub fn verify_persisted_monetary_identity(
        &self,
        expected: &ProtocolActivationIdentity,
        expected_cadence: &[MonetaryCadenceSegment],
        expected_reward_finality_policy_version: &str,
    ) -> Result<(), PulseError> {
        let record = self
            .protocol_monetary_activation_record()?
            .ok_or_else(|| storage_error("missing v3 monetary activation sidecar"))?;
        record
            .verify_expected(
                expected,
                expected_cadence,
                expected_reward_finality_policy_version,
            )
            .map_err(storage_error)
    }

    /// Verify a persisted sidecar against the canonical v3.0.0 production
    /// monetary contract. The expected chain/genesis identity remains an
    /// explicit #1049 input and is never inferred here.
    pub fn verify_persisted_production_v3_identity(
        &self,
        expected: &ProtocolActivationIdentity,
    ) -> Result<(), PulseError> {
        let record = self
            .protocol_monetary_activation_record()?
            .ok_or_else(|| storage_error("missing v3 monetary activation sidecar"))?;
        record.verify_production_v3(expected).map_err(storage_error)
    }

    /// Verify the durable sidecar against an explicit restore expectation.
    /// Missing records are accepted only through the core legacy-schema1 gate;
    /// activated or mixed expectations fail closed before any fallback decision.
    pub fn verify_persisted_protocol_identity(
        &self,
        expected: &ProtocolActivationIdentity,
    ) -> Result<ProtocolRestoreIdentityGate, PulseError> {
        let record = self.protocol_activation_record()?;
        verify_protocol_restore_identity(record.as_ref(), expected).map_err(storage_error)
    }

    /// Atomically persist the current historical runtime snapshot and its
    /// protocol-activation sidecar in the same RocksDB batch.
    ///
    /// This helper deliberately derives the identity from the current runtime
    /// state, which today means tx/header v1 with legacy or ghostdag_dev mode.
    /// It cannot be used to manufacture an activated-v2 record for a legacy
    /// `ChainState`.
    pub fn persist_chain_state_with_protocol_record(
        &self,
        state: &pulsedag_core::ChainState,
    ) -> Result<ProtocolActivationRecordV1, PulseError> {
        let observed = ProtocolActivationIdentity::legacy_from_state(state);
        let identity = if observed.consensus_mode == ProtocolConsensusMode::Legacy {
            canonical_current_legacy_identity_from_state(state)?
        } else {
            observed
        };
        let record = ProtocolActivationRecordV1::from_identity(identity).map_err(storage_error)?;
        let _write_guard = self.storage_write_guard()?;
        let meta_cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| storage_error("missing cf meta"))?;
        let mut batch = WriteBatch::default();

        self.stage_chain_state_snapshot(&mut batch, &meta_cf, state)?;
        batch.put_cf(
            &meta_cf,
            PROTOCOL_ACTIVATION_STORAGE_KEY,
            serde_json::to_vec(&record).map_err(|error| storage_error(error.to_string()))?,
        );
        self.db
            .write(batch)
            .map_err(|error| storage_error(error.to_string()))?;
        Ok(record)
    }

    fn validate_v3_monetary_state_binding(
        state: &pulsedag_core::ChainState,
        identity: &ProtocolActivationIdentity,
    ) -> Result<(), PulseError> {
        identity.validate().map_err(storage_error)?;
        if identity.chain_id != state.chain_id {
            return Err(PulseError::ChainIdMismatch);
        }
        if identity.genesis_hash != state.dag.genesis_hash {
            return Err(storage_error(
                "v3 monetary activation identity genesis does not match chain state",
            ));
        }
        if identity.dag_ordering_version != state.dag.ordering_version {
            return Err(storage_error(
                "v3 monetary activation identity DAG ordering does not match chain state",
            ));
        }
        if state.contracts.config.enabled {
            return Err(storage_error(
                "PulseDAG 1.0.0 protocol-v3 monetary activation requires smart-contract execution to remain inactive",
            ));
        }
        Ok(())
    }

    fn persist_prevalidated_monetary_records(
        &self,
        state: &pulsedag_core::ChainState,
        protocol_record: &ProtocolActivationRecordV1,
        monetary_record: &ProtocolMonetaryActivationRecordV2,
    ) -> Result<(), PulseError> {
        protocol_record.validate_internal().map_err(storage_error)?;
        monetary_record.validate_internal().map_err(storage_error)?;
        if protocol_record.identity != monetary_record.identity {
            return Err(storage_error(
                "protocol and monetary activation sidecar identities do not match",
            ));
        }

        let _write_guard = self.storage_write_guard()?;
        let meta_cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| storage_error("missing cf meta"))?;
        let mut batch = WriteBatch::default();

        self.stage_chain_state_snapshot(&mut batch, &meta_cf, state)?;
        batch.put_cf(
            &meta_cf,
            PROTOCOL_ACTIVATION_STORAGE_KEY,
            serde_json::to_vec(protocol_record)
                .map_err(|error| storage_error(error.to_string()))?,
        );
        batch.put_cf(
            &meta_cf,
            PROTOCOL_MONETARY_ACTIVATION_STORAGE_KEY,
            serde_json::to_vec(monetary_record)
                .map_err(|error| storage_error(error.to_string()))?,
        );
        self.db
            .write(batch)
            .map_err(|error| storage_error(error.to_string()))
    }

    /// Atomically persist a candidate v3 chain snapshot together with both the
    /// historical protocol sidecar and the policy+cadence monetary sidecar.
    ///
    /// The supplied identity must already match the state's chain/genesis/DAG
    /// ordering. This helper does not activate consensus; it only makes a future
    /// v3 restore fail closed on identity, policy, or cadence substitution.
    pub fn persist_chain_state_with_monetary_protocol_record(
        &self,
        state: &pulsedag_core::ChainState,
        identity: &ProtocolActivationIdentity,
        cadence_segments: &[MonetaryCadenceSegment],
        reward_finality_policy_version: &str,
    ) -> Result<ProtocolMonetaryActivationRecordV2, PulseError> {
        Self::validate_v3_monetary_state_binding(state, identity)?;

        let protocol_record =
            ProtocolActivationRecordV1::from_identity(identity.clone()).map_err(storage_error)?;
        let monetary_record = ProtocolMonetaryActivationRecordV2::from_identity_and_cadence(
            identity.clone(),
            cadence_segments,
            reward_finality_policy_version,
        )
        .map_err(storage_error)?;

        self.persist_prevalidated_monetary_records(state, &protocol_record, &monetary_record)?;
        Ok(monetary_record)
    }

    /// Atomically persist a v3 chain snapshot using the canonical production
    /// protocol, monetary cadence and reward-finality identities.
    ///
    /// Chain ID and genesis remain explicit #1049 inputs. The production record
    /// is fully constructed and verified before the atomic RocksDB batch is
    /// staged, so validation failure cannot leave partially replaced state.
    pub fn persist_chain_state_with_production_v3_protocol_record(
        &self,
        state: &pulsedag_core::ChainState,
        identity: &ProtocolActivationIdentity,
    ) -> Result<ProtocolMonetaryActivationRecordV2, PulseError> {
        Self::validate_v3_monetary_state_binding(state, identity)?;

        let protocol_record =
            ProtocolActivationRecordV1::from_identity(identity.clone()).map_err(storage_error)?;
        let monetary_record =
            ProtocolMonetaryActivationRecordV2::from_production_v3_identity(identity.clone())
                .map_err(storage_error)?;
        monetary_record
            .verify_production_v3(identity)
            .map_err(storage_error)?;

        self.persist_prevalidated_monetary_records(state, &protocol_record, &monetary_record)?;
        Ok(monetary_record)
    }

    /// Return whether snapshot + protocol sidecar + monetary sidecar are
    /// durably present together. Semantic authorization still requires
    /// verify_persisted_monetary_identity.
    pub fn monetary_protocol_snapshot_sidecar_complete(&self) -> Result<bool, PulseError> {
        let meta_cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| storage_error("missing cf meta"))?;
        let snapshot_present = self
            .db
            .get_cf(&meta_cf, CHAIN_STATE_KEY)
            .map_err(|error| storage_error(error.to_string()))?
            .is_some();
        let protocol_present = self
            .db
            .get_cf(&meta_cf, PROTOCOL_ACTIVATION_STORAGE_KEY)
            .map_err(|error| storage_error(error.to_string()))?
            .is_some();
        let monetary_present = self
            .db
            .get_cf(&meta_cf, PROTOCOL_MONETARY_ACTIVATION_STORAGE_KEY)
            .map_err(|error| storage_error(error.to_string()))?
            .is_some();
        Ok(snapshot_present && protocol_present && monetary_present)
    }

    /// Return whether the durable chain snapshot and activation sidecar are
    /// present together. This is a diagnostic invariant only; semantic restore
    /// authorization still requires `verify_persisted_protocol_identity`.
    pub fn protocol_snapshot_sidecar_complete(&self) -> Result<bool, PulseError> {
        let meta_cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| storage_error("missing cf meta"))?;
        let snapshot_present = self
            .db
            .get_cf(&meta_cf, CHAIN_STATE_KEY)
            .map_err(|error| storage_error(error.to_string()))?
            .is_some();
        let record_present = self
            .db
            .get_cf(&meta_cf, PROTOCOL_ACTIVATION_STORAGE_KEY)
            .map_err(|error| storage_error(error.to_string()))?
            .is_some();
        Ok(snapshot_present && record_present)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulsedag_core::{
        genesis::init_chain_state, init_chain_state_v3, ordering_v2::GHOSTDAG_V1_ORDERING_VERSION,
        MonetaryCadenceSegment, ProtocolActivationIdentity, ProtocolConsensusMode,
        BLOCK_HEADER_VERSION_V1, PRODUCTION_CADENCE_FINGERPRINT_V3, PRODUCTION_CADENCE_V3,
        REWARD_FINALITY_POLICY_VERSION_V3, TRANSACTION_VERSION_V1,
    };

    fn temp_db_path(test_name: &str) -> String {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir()
            .join(format!("pulsedag-storage-protocol-{test_name}-{unique}"))
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn production_v3_storage_wrapper_binds_frozen_monetary_contract() {
        let path = temp_db_path("production-v3-contract");
        let storage = Storage::open(&path).unwrap();
        let state = init_chain_state_v3(
            "pulsedag-v3-production-candidate".to_string(),
            1_800_000_123,
        )
        .unwrap();
        let identity = ProtocolActivationIdentity::activated_v2(
            state.chain_id.clone(),
            state.dag.genesis_hash.clone(),
            GHOSTDAG_V1_ORDERING_VERSION,
        );

        let record = storage
            .persist_chain_state_with_production_v3_protocol_record(&state, &identity)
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
        storage
            .verify_persisted_production_v3_identity(&identity)
            .unwrap();

        let alternate_identity = ProtocolActivationIdentity::activated_v2(
            "pulsedag-v3-production-other",
            state.dag.genesis_hash.clone(),
            GHOSTDAG_V1_ORDERING_VERSION,
        );
        assert!(storage
            .verify_persisted_production_v3_identity(&alternate_identity)
            .is_err());

        drop(storage);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn production_v3_validation_fails_before_any_atomic_state_write() {
        let path = temp_db_path("production-v3-prewrite-rejection");
        let storage = Storage::open(&path).unwrap();
        let state =
            init_chain_state_v3("pulsedag-v3-production-prewrite".to_string(), 1_800_000_124)
                .unwrap();
        let non_activated = ProtocolActivationIdentity {
            chain_id: state.chain_id.clone(),
            genesis_hash: state.dag.genesis_hash.clone(),
            transaction_protocol_version: TRANSACTION_VERSION_V1,
            block_header_protocol_version: BLOCK_HEADER_VERSION_V1,
            consensus_mode: ProtocolConsensusMode::Legacy,
            dag_ordering_version: state.dag.ordering_version.clone(),
        };

        assert!(storage
            .persist_chain_state_with_production_v3_protocol_record(&state, &non_activated)
            .is_err());
        assert!(!storage
            .monetary_protocol_snapshot_sidecar_complete()
            .unwrap());
        assert!(storage.protocol_activation_record().unwrap().is_none());
        assert!(storage
            .protocol_monetary_activation_record()
            .unwrap()
            .is_none());
        assert!(storage.load_chain_state().unwrap().is_none());

        drop(storage);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn legacy_missing_record_uses_schema1_compatibility_gate() {
        let path = temp_db_path("legacy-missing");
        let storage = Storage::open(&path).unwrap();
        let state = init_chain_state("pulsedag-testnet".to_string());
        let expected = ProtocolActivationIdentity::legacy_from_state(&state);

        assert_eq!(
            storage
                .verify_persisted_protocol_identity(&expected)
                .unwrap(),
            ProtocolRestoreIdentityGate::LegacySchema1Compatibility
        );

        drop(storage);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn snapshot_and_protocol_record_round_trip_together() {
        let path = temp_db_path("round-trip");
        let storage = Storage::open(&path).unwrap();
        let state = init_chain_state("pulsedag-testnet".to_string());
        let expected = ProtocolActivationIdentity::legacy_from_state(&state);

        let written = storage
            .persist_chain_state_with_protocol_record(&state)
            .unwrap();
        let loaded = storage.protocol_activation_record().unwrap().unwrap();

        assert_eq!(loaded, written);
        assert_eq!(loaded.identity, expected);
        assert!(storage.protocol_snapshot_sidecar_complete().unwrap());
        assert_eq!(
            storage
                .verify_persisted_protocol_identity(&expected)
                .unwrap(),
            ProtocolRestoreIdentityGate::VerifiedRecordV1
        );
        assert_eq!(
            storage.load_chain_state().unwrap().unwrap().chain_id,
            state.chain_id
        );

        drop(storage);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn legacy_runtime_ordering_marker_persists_canonical_identity() {
        let path = temp_db_path("legacy-runtime-ordering");
        let storage = Storage::open(&path).unwrap();
        let mut state = init_chain_state("pulsedag-testnet".to_string());
        let expected = ProtocolActivationIdentity::legacy_from_state(&state);
        state.dag.ordering_version = "legacy".to_string();

        let written = storage
            .persist_chain_state_with_protocol_record(&state)
            .unwrap();

        assert_eq!(written.identity, expected);
        assert_eq!(
            storage
                .protocol_activation_record()
                .unwrap()
                .unwrap()
                .identity,
            expected
        );

        drop(storage);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn unknown_legacy_runtime_ordering_marker_fails_closed() {
        let path = temp_db_path("legacy-runtime-ordering-unknown");
        let storage = Storage::open(&path).unwrap();
        let mut state = init_chain_state("pulsedag-testnet".to_string());
        state.dag.ordering_version = "unexpected-ordering".to_string();

        assert!(storage
            .persist_chain_state_with_protocol_record(&state)
            .is_err());

        drop(storage);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn activated_expectation_without_record_fails_closed() {
        let path = temp_db_path("activated-missing");
        let storage = Storage::open(&path).unwrap();
        let state = init_chain_state("pulsedag-testnet-v2".to_string());
        let expected = ProtocolActivationIdentity::activated_v2(
            state.chain_id.clone(),
            state.dag.genesis_hash.clone(),
            GHOSTDAG_V1_ORDERING_VERSION,
        );

        assert!(storage
            .verify_persisted_protocol_identity(&expected)
            .is_err());

        drop(storage);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn corrupted_persisted_record_fails_closed() {
        let path = temp_db_path("corrupt");
        let storage = Storage::open(&path).unwrap();
        let state = init_chain_state("pulsedag-testnet".to_string());
        let mut record = ProtocolActivationRecordV1::legacy_from_state(&state).unwrap();
        record.fingerprint = "00".repeat(32);
        let meta_cf = storage.db.cf_handle("meta").unwrap();
        storage
            .db
            .put_cf(
                &meta_cf,
                PROTOCOL_ACTIVATION_STORAGE_KEY,
                serde_json::to_vec(&record).unwrap(),
            )
            .unwrap();

        assert!(storage.protocol_activation_record().is_err());

        drop(storage);
        let _ = std::fs::remove_dir_all(path);
    }

    const V3_TEST_CADENCE: [MonetaryCadenceSegment; 1] = [MonetaryCadenceSegment {
        activation_score: 0,
        target_interval_ns: 1_000_000_000,
    }];
    const V3_TEST_FINALITY: &str = "reward-finality-test-v1";

    #[test]
    fn monetary_snapshot_and_both_sidecars_round_trip_atomically() {
        let path = temp_db_path("monetary-round-trip");
        let storage = Storage::open(&path).unwrap();
        let state = init_chain_state_v3("pulsedag-v3-storage-candidate".to_string(), 1_800_000_000)
            .unwrap();
        let expected = ProtocolActivationIdentity::activated_v2(
            state.chain_id.clone(),
            state.dag.genesis_hash.clone(),
            GHOSTDAG_V1_ORDERING_VERSION,
        );

        let written = storage
            .persist_chain_state_with_monetary_protocol_record(
                &state,
                &expected,
                &V3_TEST_CADENCE,
                V3_TEST_FINALITY,
            )
            .unwrap();
        let loaded = storage
            .protocol_monetary_activation_record()
            .unwrap()
            .unwrap();

        assert_eq!(loaded, written);
        assert_eq!(
            storage
                .protocol_activation_record()
                .unwrap()
                .unwrap()
                .identity,
            expected
        );
        assert!(storage
            .monetary_protocol_snapshot_sidecar_complete()
            .unwrap());
        storage
            .verify_persisted_monetary_identity(&expected, &V3_TEST_CADENCE, V3_TEST_FINALITY)
            .unwrap();

        drop(storage);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn missing_v3_monetary_sidecar_fails_closed() {
        let path = temp_db_path("monetary-missing");
        let storage = Storage::open(&path).unwrap();
        let state =
            init_chain_state_v3("pulsedag-v3-storage-missing".to_string(), 1_800_000_001).unwrap();
        let expected = ProtocolActivationIdentity::activated_v2(
            state.chain_id.clone(),
            state.dag.genesis_hash.clone(),
            GHOSTDAG_V1_ORDERING_VERSION,
        );

        assert!(storage
            .verify_persisted_monetary_identity(&expected, &V3_TEST_CADENCE, V3_TEST_FINALITY,)
            .is_err());

        drop(storage);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn persisted_monetary_cadence_substitution_fails_closed() {
        let path = temp_db_path("monetary-cadence-drift");
        let storage = Storage::open(&path).unwrap();
        let state =
            init_chain_state_v3("pulsedag-v3-storage-cadence".to_string(), 1_800_000_002).unwrap();
        let expected = ProtocolActivationIdentity::activated_v2(
            state.chain_id.clone(),
            state.dag.genesis_hash.clone(),
            GHOSTDAG_V1_ORDERING_VERSION,
        );
        storage
            .persist_chain_state_with_monetary_protocol_record(
                &state,
                &expected,
                &V3_TEST_CADENCE,
                V3_TEST_FINALITY,
            )
            .unwrap();

        let alternate = [MonetaryCadenceSegment {
            activation_score: 0,
            target_interval_ns: 500_000_000,
        }];
        assert!(storage
            .verify_persisted_monetary_identity(&expected, &alternate, V3_TEST_FINALITY,)
            .is_err());

        drop(storage);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn persisted_monetary_finality_policy_substitution_fails_closed() {
        let path = temp_db_path("monetary-finality-drift");
        let storage = Storage::open(&path).unwrap();
        let state =
            init_chain_state_v3("pulsedag-v3-storage-finality".to_string(), 1_800_000_004).unwrap();
        let expected = ProtocolActivationIdentity::activated_v2(
            state.chain_id.clone(),
            state.dag.genesis_hash.clone(),
            GHOSTDAG_V1_ORDERING_VERSION,
        );
        storage
            .persist_chain_state_with_monetary_protocol_record(
                &state,
                &expected,
                &V3_TEST_CADENCE,
                V3_TEST_FINALITY,
            )
            .unwrap();

        assert!(storage
            .verify_persisted_monetary_identity(
                &expected,
                &V3_TEST_CADENCE,
                "reward-finality-other-v1",
            )
            .is_err());

        drop(storage);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn monetary_persistence_rejects_enabled_smart_contracts() {
        let path = temp_db_path("monetary-contracts-enabled");
        let storage = Storage::open(&path).unwrap();
        let mut state =
            init_chain_state_v3("pulsedag-v3-storage-contracts".to_string(), 1_800_000_005)
                .unwrap();
        state.contracts.config.enabled = true;
        let expected = ProtocolActivationIdentity::activated_v2(
            state.chain_id.clone(),
            state.dag.genesis_hash.clone(),
            GHOSTDAG_V1_ORDERING_VERSION,
        );

        assert!(storage
            .persist_chain_state_with_monetary_protocol_record(
                &state,
                &expected,
                &V3_TEST_CADENCE,
                V3_TEST_FINALITY,
            )
            .is_err());

        drop(storage);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn corrupted_monetary_sidecar_fails_closed() {
        let path = temp_db_path("monetary-corrupt");
        let storage = Storage::open(&path).unwrap();
        let state =
            init_chain_state_v3("pulsedag-v3-storage-corrupt".to_string(), 1_800_000_003).unwrap();
        let expected = ProtocolActivationIdentity::activated_v2(
            state.chain_id.clone(),
            state.dag.genesis_hash.clone(),
            GHOSTDAG_V1_ORDERING_VERSION,
        );
        storage
            .persist_chain_state_with_monetary_protocol_record(
                &state,
                &expected,
                &V3_TEST_CADENCE,
                V3_TEST_FINALITY,
            )
            .unwrap();

        let mut record = storage
            .protocol_monetary_activation_record()
            .unwrap()
            .unwrap();
        record.monetary_cadence_segments[0].target_interval_ns = 250_000_000;
        let meta_cf = storage.db.cf_handle("meta").unwrap();
        storage
            .db
            .put_cf(
                &meta_cf,
                PROTOCOL_MONETARY_ACTIVATION_STORAGE_KEY,
                serde_json::to_vec(&record).unwrap(),
            )
            .unwrap();

        assert!(storage.protocol_monetary_activation_record().is_err());

        drop(storage);
        let _ = std::fs::remove_dir_all(path);
    }
}

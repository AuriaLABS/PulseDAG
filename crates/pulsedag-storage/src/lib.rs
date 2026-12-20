use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash as StdHash, Hasher},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, MutexGuard,
    },
    time::{SystemTime, UNIX_EPOCH},
};

use pulsedag_core::{
    errors::PulseError,
    genesis::init_chain_state,
    rebuild_state_from_blocks, rebuild_state_from_snapshot_and_blocks,
    sort_blocks_for_deterministic_replay,
    state::ChainState,
    types::{Block, Hash, OutPoint, Utxo},
};
use rocksdb::{ColumnFamilyDescriptor, WriteBatch, DB};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const CHAIN_STATE_KEY: &[u8] = b"chain_state";
const MEMPOOL_ADMISSION_HEIGHT_V1_KEY: &[u8] = b"mempool_admission_height_v1";
const MEMPOOL_ORPHAN_ADMISSION_HEIGHT_V1_KEY: &[u8] =
    b"mempool_orphan_admission_height_v1";
pub const MAX_CHAIN_STATE_BLOB_BYTES_V1: usize = 16 * 1024 * 1024 * 1024;
pub const MAX_MEMPOOL_ADMISSION_HEIGHT_SIDECAR_BYTES_V1: usize = 16 * 1024 * 1024;
pub const MAX_MEMPOOL_ORPHAN_ADMISSION_HEIGHT_SIDECAR_BYTES_V1: usize = 16 * 1024 * 1024;

fn reject_oversized_bincode(label: &str, bytes: &[u8], max: usize) -> Result<(), PulseError> {
    if bytes.len() > max {
        return Err(PulseError::StorageError(format!(
            "{label} is {} bytes; maximum is {max}",
            bytes.len()
        )));
    }
    Ok(())
}
pub const STORAGE_SCHEMA_VERSION: u32 = 1;
const STORAGE_SCHEMA_VERSION_KEY: &[u8] = b"storage_schema_version";
const CHAIN_ID_KEY: &[u8] = b"chain_id";
const SNAPSHOT_CAPTURED_AT_UNIX_KEY: &[u8] = b"snapshot_captured_at_unix";
const SNAPSHOT_METADATA_KEY: &[u8] = b"snapshot_metadata";
const ACCEPTED_STORAGE_GENERATION_KEY: &[u8] = b"accepted_storage_generation";
const RUNTIME_EVENT_PREFIX: &str = "runtime_event:";
const ACCEPTED_BLOCKS_CF: &str = "blocks";
const ORPHAN_STAGED_BLOCKS_CF: &str = "orphan_staged_blocks";
const TERMINAL_MISSING_PARENT_CF: &str = "terminal_missing_parent_metadata";
const REJECTED_BLOCK_DIAGNOSTICS_CF: &str = "rejected_block_diagnostics";

pub static ACCEPTED_STORAGE_MEMORY_MISMATCH_TOTAL: AtomicU64 = AtomicU64::new(0);
pub static ACCEPTED_STORAGE_ORPHAN_RECORD_TOTAL: AtomicU64 = AtomicU64::new(0);
pub static BLOCK_COMMIT_BATCH_FAILED_TOTAL: AtomicU64 = AtomicU64::new(0);
pub static BLOCK_COMMIT_ROLLBACK_TOTAL: AtomicU64 = AtomicU64::new(0);
pub static STARTUP_STORAGE_RECONCILIATION_TOTAL: AtomicU64 = AtomicU64::new(0);
pub static STARTUP_STORAGE_RECONCILIATION_FAILED_TOTAL: AtomicU64 = AtomicU64::new(0);
pub static SNAPSHOT_VERIFICATION_GENERATION_CHANGED_TOTAL: AtomicU64 = AtomicU64::new(0);
pub static SNAPSHOT_VERIFICATION_STABLE_FAILURE_TOTAL: AtomicU64 = AtomicU64::new(0);
pub static SNAPSHOT_VERIFICATION_RETRY_TOTAL: AtomicU64 = AtomicU64::new(0);
pub static SNAPSHOT_VERIFICATION_LAST_GENERATION: AtomicU64 = AtomicU64::new(0);
pub static SNAPSHOT_VERIFICATION_LAST_FAILED_HASH: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeEvent {
    pub timestamp_unix: u64,
    pub level: String,
    pub kind: String,
    pub message: String,
}

pub struct Storage {
    db: Arc<DB>,
    write_mutex: Mutex<()>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AcceptedStorageInvariantReport {
    pub memory_generation: String,
    pub storage_generation: String,
    pub accepted_storage_count: usize,
    pub in_memory_dag_count: usize,
    pub in_memory_accepted_hashes: Vec<Hash>,
    pub persisted_accepted_hashes: Vec<Hash>,
    pub storage_only_hashes: Vec<Hash>,
    pub memory_only_hashes: Vec<Hash>,
    pub mismatch_acceptance_sources: BTreeMap<Hash, String>,
    pub staged_hashes_present_in_accepted_storage: Vec<Hash>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RetainedSetReport {
    pub prune_boundary_height: u64,
    pub blocks_considered_total: usize,
    pub blocks_pruned_total: usize,
    pub selected_blocks_retained: usize,
    pub side_dag_blocks_retained: usize,
    pub parent_closure_blocks_retained: usize,
    pub finality_window_blocks_retained: usize,
    pub retained_storage_hash_digest: String,
    pub retained_memory_hash_digest: String,
    pub storage_only_retained_hashes: Vec<Hash>,
    pub memory_only_retained_hashes: Vec<Hash>,
    pub historical_blocks_eligible_for_deletion: Vec<Hash>,
}

fn invariant_generation(hashes: &[Hash]) -> String {
    let first = hashes.first().map(String::as_str).unwrap_or("-");
    let last = hashes.last().map(String::as_str).unwrap_or("-");
    format!("count:{}:first:{}:last:{}", hashes.len(), first, last)
}

fn retained_hash_digest(hashes: &BTreeSet<Hash>) -> String {
    let mut hasher = DefaultHasher::new();
    for hash in hashes {
        hash.hash(&mut hasher);
    }
    format!("{:016x}", hasher.finish())
}

impl AcceptedStorageInvariantReport {
    pub fn is_ok(&self) -> bool {
        self.accepted_storage_count == self.in_memory_dag_count
            && self.storage_only_hashes.is_empty()
            && self.memory_only_hashes.is_empty()
            && self.staged_hashes_present_in_accepted_storage.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StartupStorageReconciliationReport {
    pub repaired: bool,
    pub quarantined_accepted_records: Vec<Hash>,
    pub missing_accepted_records: Vec<Hash>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StorageSchemaMetadata {
    pub schema_version: u32,
    pub compatible: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SnapshotMetadata {
    pub chain_id: String,
    pub schema_version: u32,
    pub best_height: u64,
    pub selected_tip: String,
    pub state_root: String,
    pub created_at: u64,
    #[serde(default)]
    pub prune_boundary_height: Option<u64>,
    #[serde(default)]
    pub original_genesis_hash: Option<Hash>,
    #[serde(default)]
    pub omitted_parent_hashes: Vec<Hash>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PruneSafetyPlan {
    pub requested_keep_from_height: u64,
    pub effective_keep_from_height: u64,
    pub minimum_safe_keep_from_height: u64,
    pub best_height: u64,
    pub snapshot_best_height: Option<u64>,
    pub safe_restore_anchor_present: bool,
    pub can_prune: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreDrillReport {
    pub chain_id: String,
    pub used_snapshot: bool,
    pub fallback_to_full_rebuild: bool,
    pub persisted_block_count: usize,
    pub best_height: u64,
    pub best_tip_hash: String,
    pub started_at_unix: u64,
    pub completed_at_unix: u64,
    pub restore_duration_ms: u128,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotExportBundle {
    pub format_version: u32,
    pub exported_at_unix: u64,
    pub snapshot_captured_at_unix: Option<u64>,
    pub snapshot_metadata: SnapshotMetadata,
    pub snapshot: ChainState,
    pub persisted_blocks: Vec<Block>,
    #[serde(default)]
    pub chain_state_generation_at_capture: u64,
    #[serde(default)]
    pub accepted_storage_generation: u64,
    #[serde(default)]
    pub snapshot_generation: u64,
    #[serde(default)]
    pub delta_start_generation: u64,
    #[serde(default)]
    pub delta_end_generation: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SnapshotVerificationIssue {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SnapshotVerificationReport {
    pub format_version: u32,
    pub chain_id: String,
    pub expected_chain_id: Option<String>,
    pub snapshot_best_height: u64,
    pub persisted_block_count: usize,
    pub snapshot_anchor_present: bool,
    pub lineage_coherent: bool,
    pub chain_id_matches_expected: bool,
    pub replay_viable: bool,
    pub lineage_issue_count: usize,
    pub restore_guarantees_explicit: bool,
    pub recovery_confidence: String,
    pub confidence_reason: String,
    pub issue_count: usize,
    pub issues: Vec<SnapshotVerificationIssue>,
    #[serde(default)]
    pub verification_start_generation: u64,
    #[serde(default)]
    pub verification_end_generation: u64,
    #[serde(default)]
    pub verification_generation_changed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StorageAuditIssue {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StorageAuditReport {
    pub ok: bool,
    pub read_only: bool,
    pub deep_check_performed: bool,
    pub snapshot_exists: bool,
    pub snapshot_anchor_present: bool,
    pub snapshot_best_height: Option<u64>,
    pub persisted_block_count: usize,
    pub persisted_best_height: Option<u64>,
    pub lineage_coherent: bool,
    pub deep_replay_viable: Option<bool>,
    pub restore_drill_confirms_recovery: bool,
    pub recovery_confidence_non_misleading: bool,
    pub confidence_evidence_path: String,
    pub recovery_confidence: String,
    pub confidence_reason: String,
    pub issue_count: usize,
    pub issues: Vec<StorageAuditIssue>,
}

impl Storage {
    fn snapshot_bundle_for_state(
        snapshot: ChainState,
        persisted_blocks: Vec<Block>,
        exported_at_unix: u64,
        snapshot_captured_at_unix: Option<u64>,
        snapshot_metadata: SnapshotMetadata,
        accepted_storage_generation: u64,
    ) -> SnapshotExportBundle {
        let chain_state_generation_at_capture = snapshot.chain_state_generation;
        SnapshotExportBundle {
            format_version: 1,
            exported_at_unix,
            snapshot_captured_at_unix,
            snapshot_metadata,
            snapshot,
            persisted_blocks,
            chain_state_generation_at_capture,
            accepted_storage_generation,
            snapshot_generation: chain_state_generation_at_capture,
            delta_start_generation: accepted_storage_generation,
            delta_end_generation: accepted_storage_generation,
        }
    }

    fn failed_hash_metric(hash: &str) -> u64 {
        use std::hash::{Hash as StdHash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        hash.hash(&mut hasher);
        hasher.finish()
    }

    fn valid_prune_checkpoint(metadata: &SnapshotMetadata, state: &ChainState) -> bool {
        let Some(boundary_height) = metadata.prune_boundary_height else {
            return false;
        };
        boundary_height > 0
            && metadata.original_genesis_hash.as_deref() == Some(state.dag.genesis_hash.as_str())
            && !metadata.omitted_parent_hashes.is_empty()
            && !state.dag.blocks.contains_key(&state.dag.genesis_hash)
            && state
                .dag
                .blocks
                .values()
                .map(|block| block.header.height)
                .min()
                == Some(boundary_height)
    }

    pub fn chain_anchor_valid(&self, state: &ChainState) -> Result<bool, PulseError> {
        if state.dag.blocks.contains_key(&state.dag.genesis_hash) {
            return Ok(true);
        }
        Ok(self
            .snapshot_metadata()?
            .as_ref()
            .is_some_and(|metadata| Self::valid_prune_checkpoint(metadata, state)))
    }

    fn detect_lineage_issues(
        snapshot_hashes: &std::collections::BTreeSet<String>,
        persisted_hashes: &std::collections::BTreeSet<String>,
        persisted_blocks: &[Block],
        snapshot_best_height: u64,
        prune_metadata: Option<&SnapshotMetadata>,
    ) -> Vec<(String, String)> {
        let mut issues = Vec::new();
        for block in persisted_blocks {
            if block.header.height <= snapshot_best_height && !snapshot_hashes.contains(&block.hash)
            {
                issues.push((
                    "DELTA_NOT_IN_SNAPSHOT".to_string(),
                    format!(
                        "persisted block {} at height {} is not present in snapshot",
                        block.hash, block.header.height
                    ),
                ));
            }
            for parent in &block.header.parents {
                if !snapshot_hashes.contains(parent) && !persisted_hashes.contains(parent) {
                    let checkpoint_parent = prune_metadata.is_some_and(|metadata| {
                        metadata.prune_boundary_height == Some(block.header.height)
                            && metadata
                                .omitted_parent_hashes
                                .iter()
                                .any(|hash| hash == parent)
                    });
                    if !checkpoint_parent {
                        issues.push((
                            "MISSING_PARENT".to_string(),
                            format!(
                                "persisted block {} references missing parent {}",
                                block.hash, parent
                            ),
                        ));
                    }
                }
            }
        }
        issues
    }

    pub fn plan_prune_with_safety(
        &self,
        requested_keep_from_height: u64,
        best_height: u64,
        min_rollback_blocks: u64,
    ) -> Result<PruneSafetyPlan, PulseError> {
        let min_rollback_blocks = min_rollback_blocks.max(1);
        let minimum_safe_keep_from_height =
            best_height.saturating_sub(min_rollback_blocks.saturating_sub(1));
        let effective_keep_from_height =
            requested_keep_from_height.min(minimum_safe_keep_from_height);

        let snapshot = self.load_chain_state()?;
        let snapshot_best_height = snapshot.as_ref().map(|s| s.dag.best_height);
        let snapshot_anchor_present = self.snapshot_captured_at_unix()?.is_some();

        if snapshot.is_none() {
            return Ok(PruneSafetyPlan {
                requested_keep_from_height,
                effective_keep_from_height,
                minimum_safe_keep_from_height,
                best_height,
                snapshot_best_height,
                safe_restore_anchor_present: false,
                can_prune: false,
                reason: Some("validated snapshot missing".to_string()),
            });
        }

        if !snapshot_anchor_present {
            return Ok(PruneSafetyPlan {
                requested_keep_from_height,
                effective_keep_from_height,
                minimum_safe_keep_from_height,
                best_height,
                snapshot_best_height,
                safe_restore_anchor_present: false,
                can_prune: false,
                reason: Some("snapshot restore anchor metadata missing".to_string()),
            });
        }

        let snapshot_best_height = snapshot_best_height.unwrap_or(0);
        if snapshot_best_height < effective_keep_from_height {
            return Ok(PruneSafetyPlan {
                requested_keep_from_height,
                effective_keep_from_height,
                minimum_safe_keep_from_height,
                best_height,
                snapshot_best_height: Some(snapshot_best_height),
                safe_restore_anchor_present: true,
                can_prune: false,
                reason: Some(format!(
                    "snapshot height {} below effective keep_from_height {}",
                    snapshot_best_height, effective_keep_from_height
                )),
            });
        }

        Ok(PruneSafetyPlan {
            requested_keep_from_height,
            effective_keep_from_height,
            minimum_safe_keep_from_height,
            best_height,
            snapshot_best_height: Some(snapshot_best_height),
            safe_restore_anchor_present: true,
            can_prune: true,
            reason: None,
        })
    }

    fn validate_restore_inputs(
        &self,
        expected_chain_id: Option<&str>,
    ) -> Result<(ChainState, Vec<Block>), PulseError> {
        let snapshot = self
            .load_chain_state()?
            .ok_or_else(|| PulseError::StorageError("validated snapshot missing".to_string()))?;
        let metadata = self.snapshot_metadata()?.ok_or_else(|| {
            PulseError::StorageError(
                "snapshot metadata missing; restore gate requires metadata".into(),
            )
        })?;
        Self::verify_snapshot_metadata_for_state(
            Some(metadata.clone()),
            &snapshot,
            expected_chain_id,
        )?;
        if !snapshot.dag.blocks.contains_key(&snapshot.dag.genesis_hash)
            && !Self::valid_prune_checkpoint(&metadata, &snapshot)
        {
            return Err(PulseError::StorageError(
                "validated snapshot missing genesis block and valid prune metadata".to_string(),
            ));
        }
        let snapshot_max_height = snapshot
            .dag
            .blocks
            .values()
            .map(|b| b.header.height)
            .max()
            .unwrap_or(0);
        if snapshot_max_height != snapshot.dag.best_height {
            return Err(PulseError::StorageError(format!(
                "validated snapshot best_height {} does not match max DAG height {}",
                snapshot.dag.best_height, snapshot_max_height
            )));
        }
        let blocks = self.list_blocks()?;
        let snapshot_hashes = snapshot
            .dag
            .blocks
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        let persisted_hashes = blocks
            .iter()
            .map(|b| b.hash.clone())
            .collect::<std::collections::BTreeSet<_>>();
        let lineage_issues = Self::detect_lineage_issues(
            &snapshot_hashes,
            &persisted_hashes,
            &blocks,
            snapshot.dag.best_height,
            Some(&metadata),
        );
        if let Some((_, message)) = lineage_issues.first() {
            return Err(PulseError::StorageError(message.clone()));
        }
        Ok((snapshot, blocks))
    }

    pub fn open(path: &str) -> Result<Self, PulseError> {
        let cfs = vec![
            ColumnFamilyDescriptor::new(ACCEPTED_BLOCKS_CF, Default::default()),
            ColumnFamilyDescriptor::new(ORPHAN_STAGED_BLOCKS_CF, Default::default()),
            ColumnFamilyDescriptor::new(TERMINAL_MISSING_PARENT_CF, Default::default()),
            ColumnFamilyDescriptor::new(REJECTED_BLOCK_DIAGNOSTICS_CF, Default::default()),
            ColumnFamilyDescriptor::new("utxos", Default::default()),
            ColumnFamilyDescriptor::new("meta", Default::default()),
            ColumnFamilyDescriptor::new("contracts_meta", Default::default()),
            ColumnFamilyDescriptor::new("contracts_storage", Default::default()),
            ColumnFamilyDescriptor::new("contracts_receipts", Default::default()),
        ];
        let mut opts = rocksdb::Options::default();
        opts.create_if_missing(true);
        opts.create_missing_column_families(true);
        let storage = Self {
            db: Arc::new(
                DB::open_cf_descriptors(&opts, path, cfs)
                    .map_err(|e| PulseError::StorageError(e.to_string()))?,
            ),
            write_mutex: Mutex::new(()),
        };
        storage.ensure_schema_compatible()?;
        storage.reconcile_accepted_storage_at_startup()?;
        Ok(storage)
    }

    pub(crate) fn storage_write_guard(&self) -> Result<MutexGuard<'_, ()>, PulseError> {
        self.write_mutex.lock().map_err(|_| {
            PulseError::StorageError("storage write serialization lock poisoned".into())
        })
    }

    pub(crate) fn ensure_production_v3_storage_empty_locked(
        &self,
        _write_guard: &MutexGuard<'_, ()>,
    ) -> Result<(), PulseError> {
        if self
            .db
            .iterator(rocksdb::IteratorMode::Start)
            .next()
            .transpose()
            .map_err(|error| PulseError::StorageError(error.to_string()))?
            .is_some()
        {
            return Err(PulseError::StorageError(
                "production-v3 atomic bootstrap requires empty default storage namespace".into(),
            ));
        }

        for cf_name in [
            ACCEPTED_BLOCKS_CF,
            ORPHAN_STAGED_BLOCKS_CF,
            TERMINAL_MISSING_PARENT_CF,
            REJECTED_BLOCK_DIAGNOSTICS_CF,
            "utxos",
            "contracts_meta",
            "contracts_storage",
            "contracts_receipts",
        ] {
            let cf = self
                .db
                .cf_handle(cf_name)
                .ok_or_else(|| PulseError::StorageError(format!("missing cf {cf_name}")))?;
            if self
                .db
                .iterator_cf(cf, rocksdb::IteratorMode::Start)
                .next()
                .transpose()
                .map_err(|error| PulseError::StorageError(error.to_string()))?
                .is_some()
            {
                return Err(PulseError::StorageError(format!(
                    "production-v3 atomic bootstrap requires empty {cf_name} storage namespace"
                )));
            }
        }

        let meta_cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| PulseError::StorageError("missing cf meta".into()))?;
        for item in self.db.iterator_cf(meta_cf, rocksdb::IteratorMode::Start) {
            let (key, _) = item.map_err(|error| PulseError::StorageError(error.to_string()))?;
            if key.as_ref() != STORAGE_SCHEMA_VERSION_KEY {
                return Err(PulseError::StorageError(format!(
                    "production-v3 atomic bootstrap found preexisting meta key {}",
                    String::from_utf8_lossy(key.as_ref())
                )));
            }
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn write_legacy_chain_state_fixture(
        &self,
        bytes: &[u8],
    ) -> Result<(), PulseError> {
        let _write_guard = self.storage_write_guard()?;
        let meta_cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| PulseError::StorageError("missing cf meta".into()))?;
        self.db
            .put_cf(meta_cf, CHAIN_STATE_KEY, bytes)
            .map_err(|error| PulseError::StorageError(error.to_string()))
    }

    #[doc(hidden)]
    pub fn write_mempool_admission_fixture(
        &self,
        bytes: Option<&[u8]>,
    ) -> Result<(), PulseError> {
        let _write_guard = self.storage_write_guard()?;
        let meta_cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| PulseError::StorageError("missing cf meta".into()))?;
        match bytes {
            Some(bytes) => self
                .db
                .put_cf(meta_cf, MEMPOOL_ADMISSION_HEIGHT_V1_KEY, bytes)
                .map_err(|error| PulseError::StorageError(error.to_string())),
            None => self
                .db
                .delete_cf(meta_cf, MEMPOOL_ADMISSION_HEIGHT_V1_KEY)
                .map_err(|error| PulseError::StorageError(error.to_string())),
        }
    }

    #[doc(hidden)]
    pub fn write_mempool_orphan_admission_fixture(
        &self,
        bytes: &[u8],
    ) -> Result<(), PulseError> {
        let _write_guard = self.storage_write_guard()?;
        let meta_cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| PulseError::StorageError("missing cf meta".into()))?;
        self.db
            .put_cf(meta_cf, MEMPOOL_ORPHAN_ADMISSION_HEIGHT_V1_KEY, bytes)
            .map_err(|error| PulseError::StorageError(error.to_string()))
    }

    pub fn storage_schema_metadata(&self) -> Result<StorageSchemaMetadata, PulseError> {
        let cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| PulseError::StorageError("missing cf meta".into()))?;
        let schema_version = match self
            .db
            .get_cf(&cf, STORAGE_SCHEMA_VERSION_KEY)
            .map_err(|e| PulseError::StorageError(e.to_string()))?
        {
            Some(bytes) => std::str::from_utf8(&bytes)
                .map_err(|_| {
                    PulseError::StorageError(
                        "storage schema version metadata is corrupt or not utf-8".into(),
                    )
                })?
                .parse::<u32>()
                .map_err(|_| {
                    PulseError::StorageError(
                        "storage schema version metadata is corrupt or not a number".into(),
                    )
                })?,
            None => 0,
        };
        Ok(StorageSchemaMetadata {
            schema_version,
            compatible: schema_version == STORAGE_SCHEMA_VERSION,
        })
    }

    pub fn ensure_schema_compatible(&self) -> Result<(), PulseError> {
        let _write_guard = self.storage_write_guard()?;
        let cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| PulseError::StorageError("missing cf meta".into()))?;
        let raw = self
            .db
            .get_cf(&cf, STORAGE_SCHEMA_VERSION_KEY)
            .map_err(|e| PulseError::StorageError(e.to_string()))?;
        match raw {
            Some(bytes) => {
                let version = std::str::from_utf8(&bytes)
                    .ok()
                    .and_then(|raw| raw.parse::<u32>().ok())
                    .ok_or_else(|| {
                        PulseError::StorageError(
                            "storage schema version metadata is corrupt or invalid; export/snapshot the database before attempting manual repair".into(),
                        )
                    })?;
                if version > STORAGE_SCHEMA_VERSION {
                    return Err(PulseError::StorageError(format!(
                        "unsupported future storage schema version {version}; this node supports schema {STORAGE_SCHEMA_VERSION}. Start with a newer PulseDAG binary or restore from a compatible snapshot/export."
                    )));
                }
                if version < STORAGE_SCHEMA_VERSION {
                    return Err(PulseError::StorageError(format!(
                        "storage schema version {version} is older than node schema {STORAGE_SCHEMA_VERSION}; no automatic migration is available in v2.2.14. Export/snapshot before migrating."
                    )));
                }
            }
            None => {
                self.db
                    .put_cf(
                        &cf,
                        STORAGE_SCHEMA_VERSION_KEY,
                        STORAGE_SCHEMA_VERSION.to_string(),
                    )
                    .map_err(|e| PulseError::StorageError(e.to_string()))?;
            }
        }
        Ok(())
    }

    pub fn reconcile_accepted_storage_at_startup(
        &self,
    ) -> Result<StartupStorageReconciliationReport, PulseError> {
        let Some(snapshot) = self.load_chain_state()? else {
            return Ok(StartupStorageReconciliationReport {
                repaired: false,
                quarantined_accepted_records: Vec::new(),
                missing_accepted_records: Vec::new(),
            });
        };
        let accepted_cf = self
            .db
            .cf_handle(ACCEPTED_BLOCKS_CF)
            .ok_or_else(|| PulseError::StorageError("missing cf accepted blocks".into()))?;
        let quarantine_cf = self
            .db
            .cf_handle(TERMINAL_MISSING_PARENT_CF)
            .ok_or_else(|| PulseError::StorageError("missing cf terminal missing parent".into()))?;
        let accepted = self.list_blocks()?;
        let accepted_hashes = accepted
            .iter()
            .map(|block| block.hash.clone())
            .collect::<std::collections::BTreeSet<_>>();
        let memory_hashes = snapshot
            .dag
            .blocks
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();

        let mut batch = WriteBatch::default();
        let mut quarantined = Vec::new();
        for block in accepted {
            if !memory_hashes.contains(&block.hash) {
                batch.delete_cf(&accepted_cf, block.hash.as_bytes());
                batch.put_cf(
                    &quarantine_cf,
                    block.hash.as_bytes(),
                    serde_json::to_vec(&block)
                        .map_err(|e| PulseError::StorageError(e.to_string()))?,
                );
                quarantined.push(block.hash);
            }
        }
        let missing = memory_hashes
            .difference(&accepted_hashes)
            .cloned()
            .collect::<Vec<_>>();
        let min_accepted_height = accepted_hashes
            .iter()
            .filter_map(|hash| {
                snapshot
                    .dag
                    .blocks
                    .get(hash)
                    .map(|block| block.header.height)
            })
            .min();
        let missing_only_below_retained_floor = min_accepted_height
            .map(|floor| {
                missing.iter().all(|hash| {
                    snapshot
                        .dag
                        .blocks
                        .get(hash)
                        .map(|block| block.header.height < floor)
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false);
        if !missing.is_empty() && !missing_only_below_retained_floor {
            STARTUP_STORAGE_RECONCILIATION_FAILED_TOTAL.fetch_add(1, Ordering::Relaxed);
            return Err(PulseError::StorageError(format!(
                "startup accepted storage reconciliation failed: snapshot references missing accepted block records: {}",
                missing.join(",")
            )));
        }
        if !quarantined.is_empty() {
            STARTUP_STORAGE_RECONCILIATION_TOTAL.fetch_add(1, Ordering::Relaxed);
            let write_guard = self.storage_write_guard()?;
            self.db
                .write(batch)
                .map_err(|e| PulseError::StorageError(e.to_string()))?;
            drop(write_guard);
            let _ = self.append_runtime_event(
                "warn",
                "startup_storage_reconciliation",
                &format!(
                    "quarantined {} accepted block record(s) not referenced by persisted chain metadata",
                    quarantined.len()
                ),
            );
        }
        Ok(StartupStorageReconciliationReport {
            repaired: !quarantined.is_empty(),
            quarantined_accepted_records: quarantined,
            missing_accepted_records: missing,
        })
    }

    pub fn persist_block(&self, block: &Block) -> Result<(), PulseError> {
        let _write_guard = self.storage_write_guard()?;
        let cf = self
            .db
            .cf_handle(ACCEPTED_BLOCKS_CF)
            .ok_or_else(|| PulseError::StorageError("missing cf accepted blocks".into()))?;
        let meta_cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| PulseError::StorageError("missing cf meta".into()))?;
        let mut batch = WriteBatch::default();
        batch.put_cf(
            &cf,
            block.hash.as_bytes(),
            serde_json::to_vec(block).map_err(|e| PulseError::StorageError(e.to_string()))?,
        );
        self.stage_accepted_storage_generation_advance(&mut batch, &meta_cf)?;
        self.db
            .write(batch)
            .map_err(|e| PulseError::StorageError(e.to_string()))
    }

    pub fn accepted_storage_generation(&self) -> Result<u64, PulseError> {
        let cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| PulseError::StorageError("missing cf meta".into()))?;
        match self
            .db
            .get_cf(cf, ACCEPTED_STORAGE_GENERATION_KEY)
            .map_err(|e| PulseError::StorageError(e.to_string()))?
        {
            Some(bytes) => std::str::from_utf8(&bytes)
                .ok()
                .and_then(|raw| raw.parse::<u64>().ok())
                .ok_or_else(|| {
                    PulseError::StorageError(
                        "accepted storage generation metadata is corrupt".into(),
                    )
                }),
            None => Ok(0),
        }
    }

    fn stage_accepted_storage_generation_advance(
        &self,
        batch: &mut WriteBatch,
        meta_cf: &impl rocksdb::AsColumnFamilyRef,
    ) -> Result<u64, PulseError> {
        let next = self.accepted_storage_generation()?.saturating_add(1);
        batch.put_cf(
            meta_cf,
            ACCEPTED_STORAGE_GENERATION_KEY,
            next.to_string().into_bytes(),
        );
        Ok(next)
    }

    pub fn list_blocks(&self) -> Result<Vec<Block>, PulseError> {
        let cf = self
            .db
            .cf_handle(ACCEPTED_BLOCKS_CF)
            .ok_or_else(|| PulseError::StorageError("missing cf accepted blocks".into()))?;
        let iter = self.db.iterator_cf(cf, rocksdb::IteratorMode::Start);
        let mut blocks = Vec::new();
        for item in iter {
            let (_, value) = item.map_err(|e| PulseError::StorageError(e.to_string()))?;
            let block: Block = serde_json::from_slice(&value)
                .map_err(|e| PulseError::StorageError(e.to_string()))?;
            blocks.push(block);
        }
        sort_blocks_for_deterministic_replay(&mut blocks);
        Ok(blocks)
    }

    pub fn block_count(&self) -> Result<usize, PulseError> {
        let cf = self
            .db
            .cf_handle(ACCEPTED_BLOCKS_CF)
            .ok_or_else(|| PulseError::StorageError("missing cf accepted blocks".into()))?;
        let iter = self.db.iterator_cf(cf, rocksdb::IteratorMode::Start);
        let mut count = 0usize;
        for item in iter {
            item.map_err(|e| PulseError::StorageError(e.to_string()))?;
            count = count.saturating_add(1);
        }
        Ok(count)
    }

    pub fn persist_staged_orphan_block(&self, block: &Block) -> Result<(), PulseError> {
        let _write_guard = self.storage_write_guard()?;
        let cf = self
            .db
            .cf_handle(ORPHAN_STAGED_BLOCKS_CF)
            .ok_or_else(|| PulseError::StorageError("missing cf orphan staged blocks".into()))?;
        ACCEPTED_STORAGE_ORPHAN_RECORD_TOTAL.fetch_add(1, Ordering::Relaxed);
        self.db
            .put_cf(
                cf,
                block.hash.as_bytes(),
                serde_json::to_vec(block).map_err(|e| PulseError::StorageError(e.to_string()))?,
            )
            .map_err(|e| PulseError::StorageError(e.to_string()))
    }

    pub fn delete_staged_orphan_block(&self, hash: &Hash) -> Result<(), PulseError> {
        let _write_guard = self.storage_write_guard()?;
        let cf = self
            .db
            .cf_handle(ORPHAN_STAGED_BLOCKS_CF)
            .ok_or_else(|| PulseError::StorageError("missing cf orphan staged blocks".into()))?;
        self.db
            .delete_cf(cf, hash.as_bytes())
            .map_err(|e| PulseError::StorageError(e.to_string()))
    }

    pub fn list_staged_orphan_blocks(&self) -> Result<Vec<Block>, PulseError> {
        let cf = self
            .db
            .cf_handle(ORPHAN_STAGED_BLOCKS_CF)
            .ok_or_else(|| PulseError::StorageError("missing cf orphan staged blocks".into()))?;
        let mut blocks = Vec::new();
        for item in self.db.iterator_cf(cf, rocksdb::IteratorMode::Start) {
            let (_, value) = item.map_err(|e| PulseError::StorageError(e.to_string()))?;
            blocks.push(
                serde_json::from_slice(&value)
                    .map_err(|e| PulseError::StorageError(e.to_string()))?,
            );
        }
        sort_blocks_for_deterministic_replay(&mut blocks);
        Ok(blocks)
    }

    pub fn verify_accepted_storage_invariants(
        &self,
        state: &ChainState,
    ) -> Result<AcceptedStorageInvariantReport, PulseError> {
        let accepted_hashes = self
            .list_blocks()?
            .into_iter()
            .map(|block| block.hash)
            .collect::<BTreeSet<_>>();
        let memory_hashes = state.dag.blocks.keys().cloned().collect::<BTreeSet<_>>();
        let staged_hashes = self
            .list_staged_orphan_blocks()?
            .into_iter()
            .map(|block| block.hash)
            .collect::<BTreeSet<_>>();
        let storage_only_hashes = accepted_hashes
            .difference(&memory_hashes)
            .cloned()
            .collect::<Vec<_>>();
        let memory_only_hashes = memory_hashes
            .difference(&accepted_hashes)
            .cloned()
            .collect::<Vec<_>>();
        let mut mismatch_acceptance_sources = BTreeMap::new();
        for hash in storage_only_hashes.iter().chain(memory_only_hashes.iter()) {
            let source = if state.orphan_blocks.contains_key(hash) || staged_hashes.contains(hash) {
                "staged_or_missing_parent"
            } else if state.terminal_missing_parents.contains_key(hash) {
                "terminal_or_quarantined_missing_parent"
            } else if state.dag.blocks.contains_key(hash) {
                "in_memory_accepted"
            } else if accepted_hashes.contains(hash) {
                "persisted_accepted_unreferenced"
            } else {
                "unknown"
            };
            mismatch_acceptance_sources.insert(hash.clone(), source.to_string());
        }
        let in_memory_accepted_hashes = memory_hashes.iter().cloned().collect::<Vec<_>>();
        let persisted_accepted_hashes = accepted_hashes.iter().cloned().collect::<Vec<_>>();
        let report = AcceptedStorageInvariantReport {
            memory_generation: invariant_generation(&in_memory_accepted_hashes),
            storage_generation: invariant_generation(&persisted_accepted_hashes),
            accepted_storage_count: accepted_hashes.len(),
            in_memory_dag_count: memory_hashes.len(),
            in_memory_accepted_hashes,
            persisted_accepted_hashes,
            storage_only_hashes,
            memory_only_hashes,
            mismatch_acceptance_sources,
            staged_hashes_present_in_accepted_storage: staged_hashes
                .intersection(&accepted_hashes)
                .cloned()
                .collect(),
        };
        if !report.is_ok() {
            ACCEPTED_STORAGE_MEMORY_MISMATCH_TOTAL.fetch_add(1, Ordering::Relaxed);
        }
        Ok(report)
    }

    pub fn persist_utxo(&self, outpoint: &OutPoint, utxo: &Utxo) -> Result<(), PulseError> {
        let _write_guard = self.storage_write_guard()?;
        let cf = self
            .db
            .cf_handle("utxos")
            .ok_or_else(|| PulseError::StorageError("missing cf utxos".into()))?;
        let key =
            serde_json::to_vec(outpoint).map_err(|e| PulseError::StorageError(e.to_string()))?;
        let value =
            serde_json::to_vec(utxo).map_err(|e| PulseError::StorageError(e.to_string()))?;
        self.db
            .put_cf(cf, key, value)
            .map_err(|e| PulseError::StorageError(e.to_string()))
    }

    pub fn delete_utxo(&self, outpoint: &OutPoint) -> Result<(), PulseError> {
        let _write_guard = self.storage_write_guard()?;
        let cf = self
            .db
            .cf_handle("utxos")
            .ok_or_else(|| PulseError::StorageError("missing cf utxos".into()))?;
        let key =
            serde_json::to_vec(outpoint).map_err(|e| PulseError::StorageError(e.to_string()))?;
        self.db
            .delete_cf(cf, key)
            .map_err(|e| PulseError::StorageError(e.to_string()))
    }

    pub fn get_block(&self, hash: &Hash) -> Result<Option<Block>, PulseError> {
        let cf = self
            .db
            .cf_handle(ACCEPTED_BLOCKS_CF)
            .ok_or_else(|| PulseError::StorageError("missing cf accepted blocks".into()))?;
        let raw = self
            .db
            .get_cf(cf, hash.as_bytes())
            .map_err(|e| PulseError::StorageError(e.to_string()))?;
        match raw {
            Some(bytes) => Ok(Some(
                serde_json::from_slice(&bytes)
                    .map_err(|e| PulseError::StorageError(e.to_string()))?,
            )),
            None => Ok(None),
        }
    }

    pub fn persist_chain_state(&self, state: &ChainState) -> Result<(), PulseError> {
        let captured_at_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.persist_chain_state_with_captured_at(state, captured_at_unix)
    }

    fn persist_chain_state_with_captured_at(
        &self,
        state: &ChainState,
        captured_at_unix: u64,
    ) -> Result<(), PulseError> {
        let _write_guard = self.storage_write_guard()?;
        let cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| PulseError::StorageError("missing cf meta".into()))?;
        let mut batch = WriteBatch::default();
        self.stage_chain_state_snapshot_with_captured_at(&mut batch, &cf, state, captured_at_unix)?;
        self.db
            .write(batch)
            .map_err(|e| PulseError::StorageError(e.to_string()))
    }

    pub fn persist_block_and_chain_state(
        &self,
        block: &Block,
        state: &ChainState,
    ) -> Result<(), PulseError> {
        self.persist_block_and_chain_state_with_write(block, state, |db, batch| {
            db.write(batch)
                .map_err(|e| PulseError::StorageError(e.to_string()))
        })
    }

    /// Atomically persist every newly adopted accepted block together with the
    /// chain snapshot that references them. This prevents orphan adoption from
    /// advancing the in-memory DAG beyond the durable accepted-block table.
    pub fn persist_blocks_and_chain_state(
        &self,
        blocks: &[Block],
        state: &ChainState,
    ) -> Result<(), PulseError> {
        self.persist_blocks_and_chain_state_with_write(blocks, state, |db, batch| {
            db.write(batch)
                .map_err(|e| PulseError::StorageError(e.to_string()))
        })
    }

    fn persist_blocks_and_chain_state_with_write<F>(
        &self,
        blocks: &[Block],
        state: &ChainState,
        write_batch: F,
    ) -> Result<(), PulseError>
    where
        F: FnOnce(&Arc<DB>, WriteBatch) -> Result<(), PulseError>,
    {
        let _write_guard = self.storage_write_guard()?;
        let blocks_cf = self
            .db
            .cf_handle(ACCEPTED_BLOCKS_CF)
            .ok_or_else(|| PulseError::StorageError("missing cf accepted blocks".into()))?;
        let meta_cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| PulseError::StorageError("missing cf meta".into()))?;
        let mut seen = BTreeSet::new();
        let mut batch = WriteBatch::default();
        for block in blocks {
            if !seen.insert(block.hash.clone()) {
                return Err(PulseError::StorageError(format!(
                    "accepted block batch contains duplicate hash {}",
                    block.hash
                )));
            }
            let Some(state_block) = state.dag.blocks.get(&block.hash) else {
                return Err(PulseError::StorageError(format!(
                    "accepted block {} is absent from the committed chain state",
                    block.hash
                )));
            };
            if serde_json::to_vec(state_block)
                .map_err(|e| PulseError::StorageError(e.to_string()))?
                != serde_json::to_vec(block).map_err(|e| PulseError::StorageError(e.to_string()))?
            {
                return Err(PulseError::StorageError(format!(
                    "accepted block {} differs from the committed chain state",
                    block.hash
                )));
            }
            batch.put_cf(
                &blocks_cf,
                block.hash.as_bytes(),
                serde_json::to_vec(block).map_err(|e| PulseError::StorageError(e.to_string()))?,
            );
        }
        if !blocks.is_empty() {
            self.stage_accepted_storage_generation_advance(&mut batch, &meta_cf)?;
        }
        self.stage_chain_state_snapshot(&mut batch, &meta_cf, state)?;
        match write_batch(&self.db, batch) {
            Ok(()) => Ok(()),
            Err(err) => {
                BLOCK_COMMIT_BATCH_FAILED_TOTAL.fetch_add(1, Ordering::Relaxed);
                Err(err)
            }
        }
    }

    fn persist_block_and_chain_state_with_write<F>(
        &self,
        block: &Block,
        state: &ChainState,
        write_batch: F,
    ) -> Result<(), PulseError>
    where
        F: FnOnce(&Arc<DB>, WriteBatch) -> Result<(), PulseError>,
    {
        let _write_guard = self.storage_write_guard()?;
        let blocks_cf = self
            .db
            .cf_handle(ACCEPTED_BLOCKS_CF)
            .ok_or_else(|| PulseError::StorageError("missing cf accepted blocks".into()))?;
        let meta_cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| PulseError::StorageError("missing cf meta".into()))?;
        let block_value =
            serde_json::to_vec(block).map_err(|e| PulseError::StorageError(e.to_string()))?;
        let mut batch = WriteBatch::default();
        batch.put_cf(&blocks_cf, block.hash.as_bytes(), block_value);
        self.stage_accepted_storage_generation_advance(&mut batch, &meta_cf)?;
        self.stage_chain_state_snapshot(&mut batch, &meta_cf, state)?;
        match write_batch(&self.db, batch) {
            Ok(()) => Ok(()),
            Err(err) => {
                BLOCK_COMMIT_BATCH_FAILED_TOTAL.fetch_add(1, Ordering::Relaxed);
                Err(err)
            }
        }
    }

    fn snapshot_metadata_for_state(state: &ChainState, created_at: u64) -> SnapshotMetadata {
        let selected_tip = state
            .dag
            .tips
            .iter()
            .min()
            .cloned()
            .unwrap_or_else(|| state.dag.genesis_hash.clone());
        let state_root = state
            .dag
            .blocks
            .get(&selected_tip)
            .map(|block| block.header.state_root.clone())
            .unwrap_or_else(|| "unknown".to_string());
        let prune_boundary_height = if state.dag.blocks.contains_key(&state.dag.genesis_hash) {
            None
        } else {
            state
                .dag
                .blocks
                .values()
                .map(|block| block.header.height)
                .min()
        };
        let mut omitted_parent_hashes = prune_boundary_height
            .map(|boundary| {
                state
                    .dag
                    .blocks
                    .values()
                    .filter(|block| block.header.height == boundary)
                    .flat_map(|block| block.header.parents.iter().cloned())
                    .filter(|parent| !state.dag.blocks.contains_key(parent))
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        omitted_parent_hashes.sort();
        SnapshotMetadata {
            chain_id: state.chain_id.clone(),
            schema_version: STORAGE_SCHEMA_VERSION,
            best_height: state.dag.best_height,
            selected_tip,
            state_root,
            created_at,
            prune_boundary_height,
            original_genesis_hash: prune_boundary_height.map(|_| state.dag.genesis_hash.clone()),
            omitted_parent_hashes,
        }
    }

    pub fn snapshot_metadata(&self) -> Result<Option<SnapshotMetadata>, PulseError> {
        let cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| PulseError::StorageError("missing cf meta".into()))?;
        match self
            .db
            .get_cf(cf, SNAPSHOT_METADATA_KEY)
            .map_err(|e| PulseError::StorageError(e.to_string()))?
        {
            Some(bytes) => Ok(Some(
                serde_json::from_slice(&bytes)
                    .map_err(|e| PulseError::StorageError(e.to_string()))?,
            )),
            None => Ok(None),
        }
    }

    fn verify_snapshot_metadata_for_state(
        metadata: Option<SnapshotMetadata>,
        state: &ChainState,
        expected_chain_id: Option<&str>,
    ) -> Result<(), PulseError> {
        if let Some(chain_id) = expected_chain_id {
            if state.chain_id != chain_id {
                return Err(PulseError::StorageError(format!(
                    "snapshot chain_id={} does not match expected {}",
                    state.chain_id, chain_id
                )));
            }
        }
        let Some(metadata) = metadata else {
            return Err(PulseError::StorageError(
                "snapshot metadata missing; restore gate requires metadata".to_string(),
            ));
        };
        if metadata.chain_id != state.chain_id {
            return Err(PulseError::StorageError(format!(
                "snapshot metadata chain_id={} does not match state chain_id={}",
                metadata.chain_id, state.chain_id
            )));
        }
        if metadata.schema_version != STORAGE_SCHEMA_VERSION {
            return Err(PulseError::StorageError(format!(
                "snapshot schema_version={} is not compatible with node schema {}",
                metadata.schema_version, STORAGE_SCHEMA_VERSION
            )));
        }
        let computed = Self::snapshot_metadata_for_state(state, metadata.created_at);
        if metadata.best_height != computed.best_height
            || metadata.selected_tip != computed.selected_tip
            || metadata.state_root != computed.state_root
            || metadata.prune_boundary_height != computed.prune_boundary_height
            || metadata.original_genesis_hash != computed.original_genesis_hash
            || metadata.omitted_parent_hashes != computed.omitted_parent_hashes
        {
            return Err(PulseError::StorageError(format!(
                "snapshot metadata mismatch: expected height={} tip={} state_root={}, got height={} tip={} state_root={}",
                computed.best_height,
                computed.selected_tip,
                computed.state_root,
                metadata.best_height,
                metadata.selected_tip,
                metadata.state_root
            )));
        }
        Ok(())
    }

    fn stage_chain_state_snapshot(
        &self,
        batch: &mut WriteBatch,
        meta_cf: &impl rocksdb::AsColumnFamilyRef,
        state: &ChainState,
    ) -> Result<(), PulseError> {
        let captured_at_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.stage_chain_state_snapshot_with_captured_at(batch, meta_cf, state, captured_at_unix)
    }

    fn stage_chain_state_snapshot_with_captured_at(
        &self,
        batch: &mut WriteBatch,
        meta_cf: &impl rocksdb::AsColumnFamilyRef,
        state: &ChainState,
        captured_at_unix: u64,
    ) -> Result<(), PulseError> {
        let value =
            bincode::serialize(state).map_err(|e| PulseError::StorageError(e.to_string()))?;
        reject_oversized_bincode(
            "chain_state blob",
            &value,
            MAX_CHAIN_STATE_BLOB_BYTES_V1,
        )?;
        let metadata = Self::snapshot_metadata_for_state(state, captured_at_unix);
        batch.put_cf(meta_cf, CHAIN_STATE_KEY, value);
        let mut admission_height = BTreeMap::<Hash, u64>::new();
        for (txid, height) in &state.mempool.admission_height {
            if state.mempool.transactions.contains_key(txid) {
                admission_height.insert(txid.clone(), *height);
            }
        }
        let admission_bytes = bincode::serialize(&admission_height)
            .map_err(|e| PulseError::StorageError(e.to_string()))?;
        reject_oversized_bincode(
            "mempool admission-height sidecar",
            &admission_bytes,
            MAX_MEMPOOL_ADMISSION_HEIGHT_SIDECAR_BYTES_V1,
        )?;
        batch.put_cf(meta_cf, MEMPOOL_ADMISSION_HEIGHT_V1_KEY, admission_bytes);
        let mut orphan_admission_height = BTreeMap::<Hash, u64>::new();
        for (txid, height) in &state.mempool.orphan_admission_height {
            if state.mempool.orphan_transactions.contains_key(txid) {
                orphan_admission_height.insert(txid.clone(), *height);
            }
        }
        let orphan_bytes = bincode::serialize(&orphan_admission_height)
            .map_err(|e| PulseError::StorageError(e.to_string()))?;
        reject_oversized_bincode(
            "mempool orphan admission-height sidecar",
            &orphan_bytes,
            MAX_MEMPOOL_ORPHAN_ADMISSION_HEIGHT_SIDECAR_BYTES_V1,
        )?;
        batch.put_cf(
            meta_cf,
            MEMPOOL_ORPHAN_ADMISSION_HEIGHT_V1_KEY,
            orphan_bytes,
        );
        batch.put_cf(
            meta_cf,
            STORAGE_SCHEMA_VERSION_KEY,
            STORAGE_SCHEMA_VERSION.to_string(),
        );
        batch.put_cf(meta_cf, CHAIN_ID_KEY, state.chain_id.as_bytes());
        batch.put_cf(
            meta_cf,
            SNAPSHOT_METADATA_KEY,
            serde_json::to_vec(&metadata).map_err(|e| PulseError::StorageError(e.to_string()))?,
        );
        batch.put_cf(
            meta_cf,
            SNAPSHOT_CAPTURED_AT_UNIX_KEY,
            captured_at_unix.to_string().into_bytes(),
        );
        Ok(())
    }

    pub fn load_chain_state(&self) -> Result<Option<ChainState>, PulseError> {
        let cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| PulseError::StorageError("missing cf meta".into()))?;
        let Some(bytes) = self
            .db
            .get_cf(&cf, CHAIN_STATE_KEY)
            .map_err(|e| PulseError::StorageError(e.to_string()))?
        else {
            return Ok(None);
        };
        reject_oversized_bincode("chain_state blob", &bytes, MAX_CHAIN_STATE_BLOB_BYTES_V1)?;
        let mut state: ChainState = bincode::deserialize(&bytes)
            .map_err(|e| PulseError::StorageError(e.to_string()))?;
        state.mempool.admission_height.clear();
        if let Some(sidecar) = self
            .db
            .get_cf(&cf, MEMPOOL_ADMISSION_HEIGHT_V1_KEY)
            .map_err(|e| PulseError::StorageError(e.to_string()))?
        {
            reject_oversized_bincode(
                "mempool admission-height sidecar",
                &sidecar,
                MAX_MEMPOOL_ADMISSION_HEIGHT_SIDECAR_BYTES_V1,
            )?;
            match bincode::deserialize::<BTreeMap<Hash, u64>>(&sidecar) {
                Ok(persisted) => {
                    for (txid, height) in persisted {
                        if state.mempool.transactions.contains_key(&txid) {
                            state.mempool.admission_height.insert(txid, height);
                        }
                    }
                }
                Err(error) => {
                    let _ = self.append_runtime_event(
                        "warn",
                        "mempool_admission_height_sidecar_corrupt_recovered",
                        &format!(
                            "ignored corrupt optional live admission-height sidecar: {error}"
                        ),
                    );
                }
            }
        }
        state.mempool.orphan_admission_height.clear();
        if let Some(sidecar) = self
            .db
            .get_cf(&cf, MEMPOOL_ORPHAN_ADMISSION_HEIGHT_V1_KEY)
            .map_err(|e| PulseError::StorageError(e.to_string()))?
        {
            reject_oversized_bincode(
                "mempool orphan admission-height sidecar",
                &sidecar,
                MAX_MEMPOOL_ORPHAN_ADMISSION_HEIGHT_SIDECAR_BYTES_V1,
            )?;
            match bincode::deserialize::<BTreeMap<Hash, u64>>(&sidecar) {
                Ok(persisted) => {
                    for (txid, height) in persisted {
                        if state.mempool.orphan_transactions.contains_key(&txid) {
                            state.mempool.orphan_admission_height.insert(txid, height);
                        }
                    }
                }
                Err(error) => {
                    let _ = self.append_runtime_event(
                        "warn",
                        "mempool_orphan_admission_height_sidecar_corrupt_recovered",
                        &format!(
                            "ignored corrupt optional orphan admission-height sidecar: {error}"
                        ),
                    );
                }
            }
        }
        Ok(Some(state))
    }

    pub fn load_or_init_genesis(&self, chain_id: String) -> Result<ChainState, PulseError> {
        match self.load_chain_state() {
            Ok(Some(state)) => return Ok(state),
            Ok(None) => {}
            Err(snapshot_err) => {
                let blocks = self.list_blocks()?;
                if blocks.is_empty() {
                    return Err(snapshot_err);
                }
                let _ = self.append_runtime_event(
                    "warn",
                    "startup_snapshot_decode_failed_fallback_full",
                    &format!(
                        "startup snapshot decode failed and full rebuild fallback engaged: {}",
                        snapshot_err
                    ),
                );
                let rebuilt = rebuild_state_from_blocks(chain_id, blocks)?;
                self.persist_chain_state(&rebuilt)?;
                return Ok(rebuilt);
            }
        }
        let blocks = self.list_blocks()?;
        if !blocks.is_empty() {
            let rebuilt = rebuild_state_from_blocks(chain_id, blocks)?;
            self.persist_chain_state(&rebuilt)?;
            return Ok(rebuilt);
        }
        let state = init_chain_state(chain_id);
        for block in state.dag.blocks.values() {
            self.persist_block_and_chain_state(block, &state)?;
        }
        Ok(state)
    }

    pub fn replay_blocks_or_init(&self, chain_id: String) -> Result<ChainState, PulseError> {
        let blocks = self.list_blocks()?;
        let snapshot = self.load_chain_state();
        if let Ok(Some(snapshot)) = snapshot {
            match rebuild_state_from_snapshot_and_blocks(snapshot, blocks.clone()) {
                Ok(state) => {
                    self.persist_chain_state(&state)?;
                    return Ok(state);
                }
                Err(snapshot_delta_err) => {
                    if blocks.is_empty() {
                        return Err(snapshot_delta_err);
                    }
                    let _ = self.append_runtime_event(
                        "warn",
                        "snapshot_delta_replay_failed_fallback_full",
                        &format!(
                            "snapshot+delta replay failed and full rebuild fallback engaged: {}",
                            snapshot_delta_err
                        ),
                    );
                    let state = rebuild_state_from_blocks(chain_id, blocks)?;
                    self.persist_chain_state(&state)?;
                    return Ok(state);
                }
            }
        } else if let Err(snapshot_err) = snapshot {
            if blocks.is_empty() {
                return Err(snapshot_err);
            }
            let _ = self.append_runtime_event(
                "warn",
                "snapshot_decode_failed_fallback_full",
                &format!(
                    "snapshot decode failed and full rebuild fallback engaged: {}",
                    snapshot_err
                ),
            );
            let state = rebuild_state_from_blocks(chain_id, blocks)?;
            self.persist_chain_state(&state)?;
            return Ok(state);
        }
        if blocks.is_empty() {
            return self.load_or_init_genesis(chain_id);
        }
        let state = rebuild_state_from_blocks(chain_id, blocks)?;
        self.persist_chain_state(&state)?;
        Ok(state)
    }

    pub fn verify_snapshot_bundle(
        &self,
        bundle: &SnapshotExportBundle,
        expected_chain_id: Option<&str>,
    ) -> SnapshotVerificationReport {
        let mut issues = Vec::new();
        let verification_start_generation = self.accepted_storage_generation().unwrap_or(0);
        if bundle.format_version != 1 {
            issues.push(SnapshotVerificationIssue {
                code: "SNAPSHOT_BUNDLE_UNSUPPORTED_FORMAT".to_string(),
                message: format!(
                    "snapshot bundle format_version={} is unsupported (expected 1)",
                    bundle.format_version
                ),
            });
        }
        let expected_chain_id_owned = expected_chain_id.map(|v| v.to_string());
        let chain_id_matches_expected = expected_chain_id
            .map(|v| bundle.snapshot.chain_id == v)
            .unwrap_or(true);
        if !chain_id_matches_expected {
            issues.push(SnapshotVerificationIssue {
                code: "SNAPSHOT_BUNDLE_CHAIN_ID_MISMATCH".to_string(),
                message: format!(
                    "bundle chain_id={} does not match expected {}",
                    bundle.snapshot.chain_id,
                    expected_chain_id.unwrap_or_default()
                ),
            });
        }
        if !bundle
            .snapshot
            .dag
            .blocks
            .contains_key(&bundle.snapshot.dag.genesis_hash)
            && !Self::valid_prune_checkpoint(&bundle.snapshot_metadata, &bundle.snapshot)
        {
            issues.push(SnapshotVerificationIssue {
                code: "SNAPSHOT_BUNDLE_MISSING_GENESIS".to_string(),
                message: "snapshot is missing genesis and valid prune metadata".to_string(),
            });
        }

        let snapshot_max_height = bundle
            .snapshot
            .dag
            .blocks
            .values()
            .map(|b| b.header.height)
            .max()
            .unwrap_or(0);
        if snapshot_max_height != bundle.snapshot.dag.best_height {
            issues.push(SnapshotVerificationIssue {
                code: "SNAPSHOT_BUNDLE_BEST_HEIGHT_INCOHERENT".to_string(),
                message: format!(
                    "snapshot best_height {} does not match max DAG height {}",
                    bundle.snapshot.dag.best_height, snapshot_max_height
                ),
            });
        }

        let verification_generation_changed = bundle.delta_start_generation
            != bundle.delta_end_generation
            || bundle.snapshot_generation != bundle.chain_state_generation_at_capture;
        if verification_generation_changed {
            SNAPSHOT_VERIFICATION_GENERATION_CHANGED_TOTAL.fetch_add(1, Ordering::Relaxed);
            issues.push(SnapshotVerificationIssue {
                code: "SNAPSHOT_BUNDLE_VERIFICATION_GENERATION_CHANGED".to_string(),
                message: format!(
                    "verification_generation_changed: snapshot_generation={} capture_generation={} delta_start_generation={} delta_end_generation={} accepted_storage_generation={} verification_start_generation={}",
                    bundle.snapshot_generation,
                    bundle.chain_state_generation_at_capture,
                    bundle.delta_start_generation,
                    bundle.delta_end_generation,
                    bundle.accepted_storage_generation,
                    verification_start_generation
                ),
            });
        }

        let snapshot_hashes = bundle
            .snapshot
            .dag
            .blocks
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        let persisted_hashes = bundle
            .persisted_blocks
            .iter()
            .map(|b| b.hash.clone())
            .collect::<std::collections::BTreeSet<_>>();
        let lineage_issues = if verification_generation_changed {
            Vec::new()
        } else {
            Self::detect_lineage_issues(
                &snapshot_hashes,
                &persisted_hashes,
                &bundle.persisted_blocks,
                bundle.snapshot.dag.best_height,
                Some(&bundle.snapshot_metadata),
            )
        };
        let lineage_issue_count = lineage_issues.len();
        for (code, message) in lineage_issues {
            if code == "DELTA_NOT_IN_SNAPSHOT" {
                SNAPSHOT_VERIFICATION_STABLE_FAILURE_TOTAL.fetch_add(1, Ordering::Relaxed);
                SNAPSHOT_VERIFICATION_LAST_GENERATION
                    .store(bundle.snapshot_generation, Ordering::Relaxed);
                if let Some(hash) = message.split_whitespace().nth(2) {
                    SNAPSHOT_VERIFICATION_LAST_FAILED_HASH
                        .store(Self::failed_hash_metric(hash), Ordering::Relaxed);
                }
            }
            issues.push(SnapshotVerificationIssue {
                code: format!("SNAPSHOT_BUNDLE_{code}"),
                message,
            });
        }

        let replay_viable = rebuild_state_from_snapshot_and_blocks(
            bundle.snapshot.clone(),
            bundle.persisted_blocks.clone(),
        )
        .is_ok();
        if !replay_viable {
            issues.push(SnapshotVerificationIssue {
                code: "SNAPSHOT_BUNDLE_REPLAY_FAILED".to_string(),
                message: "snapshot+delta replay validation failed".to_string(),
            });
        }
        let snapshot_anchor_present = bundle.snapshot_captured_at_unix.is_some();
        let expected_metadata = Self::snapshot_metadata_for_state(
            &bundle.snapshot,
            bundle.snapshot_metadata.created_at,
        );
        if bundle.snapshot_metadata.chain_id != expected_metadata.chain_id {
            issues.push(SnapshotVerificationIssue {
                code: "SNAPSHOT_BUNDLE_METADATA_CHAIN_ID_MISMATCH".to_string(),
                message: format!(
                    "snapshot metadata chain_id={} does not match state chain_id={}",
                    bundle.snapshot_metadata.chain_id, expected_metadata.chain_id
                ),
            });
        }
        if bundle.snapshot_metadata.schema_version != STORAGE_SCHEMA_VERSION {
            issues.push(SnapshotVerificationIssue {
                code: "SNAPSHOT_BUNDLE_SCHEMA_VERSION_MISMATCH".to_string(),
                message: format!(
                    "snapshot schema_version={} is unsupported (expected {})",
                    bundle.snapshot_metadata.schema_version, STORAGE_SCHEMA_VERSION
                ),
            });
        }
        if bundle.snapshot_metadata.best_height != expected_metadata.best_height
            || bundle.snapshot_metadata.selected_tip != expected_metadata.selected_tip
            || bundle.snapshot_metadata.state_root != expected_metadata.state_root
            || bundle.snapshot_metadata.prune_boundary_height
                != expected_metadata.prune_boundary_height
            || bundle.snapshot_metadata.original_genesis_hash
                != expected_metadata.original_genesis_hash
            || bundle.snapshot_metadata.omitted_parent_hashes
                != expected_metadata.omitted_parent_hashes
        {
            issues.push(SnapshotVerificationIssue {
                code: "SNAPSHOT_BUNDLE_METADATA_STATE_ROOT_MISMATCH".to_string(),
                message: format!(
                    "snapshot metadata does not match state: expected height={} tip={} state_root={}, got height={} tip={} state_root={}",
                    expected_metadata.best_height,
                    expected_metadata.selected_tip,
                    expected_metadata.state_root,
                    bundle.snapshot_metadata.best_height,
                    bundle.snapshot_metadata.selected_tip,
                    bundle.snapshot_metadata.state_root
                ),
            });
        }
        if !snapshot_anchor_present {
            issues.push(SnapshotVerificationIssue {
                code: "SNAPSHOT_BUNDLE_ANCHOR_MISSING".to_string(),
                message: "snapshot restore anchor metadata missing from bundle".to_string(),
            });
        }
        let lineage_coherent = !issues.iter().any(|issue| {
            issue.code == "SNAPSHOT_BUNDLE_DELTA_NOT_IN_SNAPSHOT"
                || issue.code == "SNAPSHOT_BUNDLE_MISSING_PARENT"
        });
        let (recovery_confidence, confidence_reason) =
            if !snapshot_anchor_present || !lineage_coherent || !replay_viable {
                (
                    "low".to_string(),
                    "snapshot lineage or replay evidence is incomplete".to_string(),
                )
            } else if chain_id_matches_expected {
                (
                    "high".to_string(),
                    "snapshot anchor, lineage, and replay checks all passed".to_string(),
                )
            } else {
                (
                    "medium".to_string(),
                    "replay is viable but chain_id mismatch blocks operator trust".to_string(),
                )
            };
        let verification_end_generation = self.accepted_storage_generation().unwrap_or(0);
        let verification_generation_changed = verification_generation_changed
            || verification_start_generation != verification_end_generation;
        if verification_start_generation != verification_end_generation {
            SNAPSHOT_VERIFICATION_GENERATION_CHANGED_TOTAL.fetch_add(1, Ordering::Relaxed);
            issues.push(SnapshotVerificationIssue {
                code: "SNAPSHOT_BUNDLE_VERIFICATION_GENERATION_CHANGED".to_string(),
                message: format!(
                    "verification_generation_changed: verification_start_generation={} verification_end_generation={}",
                    verification_start_generation, verification_end_generation
                ),
            });
        }
        let restore_guarantees_explicit = issues.is_empty();
        let issue_count = issues.len();
        SnapshotVerificationReport {
            format_version: bundle.format_version,
            chain_id: bundle.snapshot.chain_id.clone(),
            expected_chain_id: expected_chain_id_owned,
            snapshot_best_height: bundle.snapshot.dag.best_height,
            persisted_block_count: bundle.persisted_blocks.len(),
            snapshot_anchor_present,
            lineage_coherent,
            chain_id_matches_expected,
            replay_viable,
            lineage_issue_count,
            restore_guarantees_explicit,
            recovery_confidence,
            confidence_reason,
            issue_count,
            issues,
            verification_start_generation,
            verification_end_generation,
            verification_generation_changed,
        }
    }

    pub fn export_snapshot_bundle(
        &self,
        expected_chain_id: Option<&str>,
    ) -> Result<(SnapshotExportBundle, SnapshotVerificationReport), PulseError> {
        for attempt in 0..3 {
            let accepted_start_generation = self.accepted_storage_generation()?;
            let snapshot = self.load_chain_state()?.ok_or_else(|| {
                PulseError::StorageError("validated snapshot missing".to_string())
            })?;
            let persisted_blocks = self.list_blocks()?;
            let accepted_end_generation = self.accepted_storage_generation()?;
            let exported_at_unix = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let mut bundle = Self::snapshot_bundle_for_state(
                snapshot.clone(),
                persisted_blocks,
                exported_at_unix,
                self.snapshot_captured_at_unix()?,
                self.snapshot_metadata()?.unwrap_or_else(|| {
                    Self::snapshot_metadata_for_state(&snapshot, exported_at_unix)
                }),
                accepted_end_generation,
            );
            bundle.delta_start_generation = accepted_start_generation;
            bundle.delta_end_generation = accepted_end_generation;

            let report = self.verify_snapshot_bundle(&bundle, expected_chain_id);
            if report.verification_generation_changed {
                SNAPSHOT_VERIFICATION_RETRY_TOTAL.fetch_add(1, Ordering::Relaxed);
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(10 * (attempt + 1)));
                    continue;
                }
                return Err(PulseError::StorageError(format!(
                    "snapshot export verification discarded after generation-changed retries: {}",
                    report
                        .issues
                        .iter()
                        .map(|issue| format!("{}={}", issue.code, issue.message))
                        .collect::<Vec<_>>()
                        .join("; ")
                )));
            }
            if !report.restore_guarantees_explicit {
                return Err(PulseError::StorageError(format!(
                    "snapshot export verification failed: {}",
                    report
                        .issues
                        .iter()
                        .map(|issue| format!("{}={}", issue.code, issue.message))
                        .collect::<Vec<_>>()
                        .join("; ")
                )));
            }
            return Ok((bundle, report));
        }
        unreachable!("bounded snapshot verification retry loop always returns")
    }

    pub fn import_snapshot_bundle(
        &self,
        bundle: SnapshotExportBundle,
        expected_chain_id: Option<&str>,
    ) -> Result<SnapshotVerificationReport, PulseError> {
        let report = self.verify_snapshot_bundle(&bundle, expected_chain_id);
        if !report.restore_guarantees_explicit {
            return Err(PulseError::StorageError(format!(
                "snapshot import verification failed: {}",
                report
                    .issues
                    .iter()
                    .map(|issue| format!("{}={}", issue.code, issue.message))
                    .collect::<Vec<_>>()
                    .join("; ")
            )));
        }

        let _write_guard = self.storage_write_guard()?;
        let blocks_cf = self
            .db
            .cf_handle(ACCEPTED_BLOCKS_CF)
            .ok_or_else(|| PulseError::StorageError("missing cf accepted blocks".into()))?;
        let meta_cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| PulseError::StorageError("missing cf meta".into()))?;
        let existing_blocks = self.list_blocks()?;
        let mut batch = WriteBatch::default();
        for block in existing_blocks {
            batch.delete_cf(&blocks_cf, block.hash.as_bytes());
        }
        for block in &bundle.persisted_blocks {
            batch.put_cf(
                &blocks_cf,
                block.hash.as_bytes(),
                serde_json::to_vec(block).map_err(|e| PulseError::StorageError(e.to_string()))?,
            );
        }
        self.stage_chain_state_snapshot_with_captured_at(
            &mut batch,
            &meta_cf,
            &bundle.snapshot,
            bundle
                .snapshot_captured_at_unix
                .unwrap_or(bundle.exported_at_unix),
        )?;
        self.db
            .write(batch)
            .map_err(|e| PulseError::StorageError(e.to_string()))?;

        Ok(report)
    }

    pub fn replay_from_validated_snapshot_and_delta(
        &self,
        expected_chain_id: Option<&str>,
    ) -> Result<ChainState, PulseError> {
        let (snapshot, blocks) = self.validate_restore_inputs(expected_chain_id)?;
        let state = rebuild_state_from_snapshot_and_blocks(snapshot, blocks)?;
        let captured_at_unix = self.snapshot_captured_at_unix()?.unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        });
        self.persist_chain_state_with_captured_at(&state, captured_at_unix)?;
        Ok(state)
    }

    pub fn restore_drill_snapshot_and_delta(
        &self,
        chain_id: String,
    ) -> Result<RestoreDrillReport, PulseError> {
        let started = std::time::Instant::now();
        let started_at_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let (snapshot, persisted_blocks) = self.validate_restore_inputs(Some(&chain_id))?;
        let persisted_block_count = persisted_blocks.len();
        let state = rebuild_state_from_snapshot_and_blocks(snapshot, persisted_blocks)?;
        let best_tip_hash = state
            .dag
            .tips
            .iter()
            .min()
            .cloned()
            .unwrap_or_else(|| state.dag.genesis_hash.clone());

        self.persist_chain_state(&state)?;
        let restore_duration_ms = started.elapsed().as_millis();
        let completed_at_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(started_at_unix);
        let _ = self.append_runtime_event(
            "info",
            "restore_drill_completed",
            &format!(
                "restore drill completed in {} ms (chain_id={}, used_snapshot={}, fallback_to_full_rebuild={}, persisted_block_count={}, best_height={}, best_tip={})",
                restore_duration_ms, chain_id, true, false, persisted_block_count, state.dag.best_height, best_tip_hash
            ),
        );
        Ok(RestoreDrillReport {
            chain_id,
            used_snapshot: true,
            fallback_to_full_rebuild: false,
            persisted_block_count,
            best_height: state.dag.best_height,
            best_tip_hash,
            started_at_unix,
            completed_at_unix,
            restore_duration_ms,
        })
    }

    pub fn snapshot_exists(&self) -> Result<bool, PulseError> {
        Ok(self.load_chain_state()?.is_some())
    }

    pub fn audit_state_integrity(
        &self,
        expected_chain_id: Option<&str>,
        deep_check: bool,
    ) -> Result<StorageAuditReport, PulseError> {
        let mut issues = Vec::new();
        let snapshot = self.load_chain_state();
        let blocks = self.list_blocks()?;
        let persisted_block_count = blocks.len();
        let persisted_best_height = blocks.iter().map(|b| b.header.height).max();
        let snapshot_anchor_present = self.snapshot_captured_at_unix()?.is_some();
        let block_hashes = blocks
            .iter()
            .map(|b| b.hash.clone())
            .collect::<std::collections::BTreeSet<_>>();

        let mut snapshot_exists = false;
        let mut snapshot_best_height = None;
        let mut deep_replay_viable = None;
        match snapshot {
            Ok(Some(state)) => {
                snapshot_exists = true;
                snapshot_best_height = Some(state.dag.best_height);
                if let Some(chain_id) = expected_chain_id {
                    if state.chain_id != chain_id {
                        issues.push(StorageAuditIssue {
                            code: "SNAPSHOT_CHAIN_ID_MISMATCH".to_string(),
                            message: format!(
                                "snapshot chain_id={} does not match expected {}",
                                state.chain_id, chain_id
                            ),
                        });
                    }
                }
            }
            Ok(None) => {}
            Err(err) => {
                issues.push(StorageAuditIssue {
                    code: "SNAPSHOT_DECODE_FAILED".to_string(),
                    message: err.to_string(),
                });
            }
        }

        for block in &blocks {
            let header = &block.header;
            if header.height == 0 {
                continue;
            }
            if header.parents.is_empty() {
                issues.push(StorageAuditIssue {
                    code: "BLOCK_MISSING_PARENTS".to_string(),
                    message: format!(
                        "block {} at height {} has no parents",
                        block.hash, header.height
                    ),
                });
            }
            for parent in &header.parents {
                if !block_hashes.contains(parent) && !snapshot_exists {
                    issues.push(StorageAuditIssue {
                        code: "BLOCK_PARENT_MISSING_IN_STORAGE".to_string(),
                        message: format!(
                            "block {} references parent {} not found in persisted set",
                            block.hash, parent
                        ),
                    });
                }
            }
        }

        if deep_check {
            if let Ok(Some(snapshot_state)) = self.load_chain_state() {
                deep_replay_viable = Some(true);
                if let Err(err) =
                    rebuild_state_from_snapshot_and_blocks(snapshot_state, blocks.clone())
                {
                    deep_replay_viable = Some(false);
                    issues.push(StorageAuditIssue {
                        code: "DEEP_REPLAY_FAILED".to_string(),
                        message: err.to_string(),
                    });
                }
            } else if !blocks.is_empty() {
                deep_replay_viable = Some(false);
                if let Some(chain_id) = expected_chain_id {
                    if let Err(err) =
                        rebuild_state_from_blocks(chain_id.to_string(), blocks.clone())
                    {
                        issues.push(StorageAuditIssue {
                            code: "DEEP_REBUILD_FAILED".to_string(),
                            message: err.to_string(),
                        });
                    }
                }
            }
        }
        let lineage_coherent = {
            if let Ok(Some(snapshot_state)) = self.load_chain_state() {
                let snapshot_hashes = snapshot_state
                    .dag
                    .blocks
                    .keys()
                    .cloned()
                    .collect::<std::collections::BTreeSet<_>>();
                let metadata = self.snapshot_metadata().ok().flatten();
                Self::detect_lineage_issues(
                    &snapshot_hashes,
                    &block_hashes,
                    &blocks,
                    snapshot_state.dag.best_height,
                    metadata.as_ref(),
                )
                .is_empty()
            } else {
                issues
                    .iter()
                    .all(|i| i.code != "BLOCK_PARENT_MISSING_IN_STORAGE")
            }
        };
        let restore_drill_confirms_recovery = self
            .list_runtime_events(100)?
            .into_iter()
            .any(|e| e.kind == "restore_drill_completed");
        let (recovery_confidence, confidence_reason, confidence_evidence_path) =
            if !snapshot_exists || !snapshot_anchor_present {
                (
                    "low".to_string(),
                    "validated snapshot and anchor metadata are both required".to_string(),
                    "snapshot+anchor".to_string(),
                )
            } else if !lineage_coherent || deep_replay_viable == Some(false) {
                (
                    "low".to_string(),
                    "lineage or deep replay checks failed, so recovery confidence remains low"
                        .to_string(),
                    "lineage+deep_replay".to_string(),
                )
            } else if restore_drill_confirms_recovery {
                (
                    "high".to_string(),
                    "snapshot lineage, deep replay, and recent restore drill evidence are coherent"
                        .to_string(),
                    "lineage+deep_replay+restore_drill".to_string(),
                )
            } else {
                (
                "medium".to_string(),
                "snapshot lineage and replay checks passed without recent restore drill evidence"
                    .to_string(),
                "lineage+deep_replay".to_string(),
            )
            };
        let recovery_confidence_non_misleading =
            recovery_confidence != "high" || restore_drill_confirms_recovery;

        let issue_count = issues.len();
        Ok(StorageAuditReport {
            ok: issue_count == 0,
            read_only: true,
            deep_check_performed: deep_check,
            snapshot_exists,
            snapshot_anchor_present,
            snapshot_best_height,
            persisted_block_count,
            persisted_best_height,
            lineage_coherent,
            deep_replay_viable,
            restore_drill_confirms_recovery,
            recovery_confidence_non_misleading,
            confidence_evidence_path,
            recovery_confidence,
            confidence_reason,
            issue_count,
            issues,
        })
    }

    pub fn snapshot_captured_at_unix(&self) -> Result<Option<u64>, PulseError> {
        let cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| PulseError::StorageError("missing cf meta".into()))?;
        let raw = self
            .db
            .get_cf(cf, SNAPSHOT_CAPTURED_AT_UNIX_KEY)
            .map_err(|e| PulseError::StorageError(e.to_string()))?;
        match raw {
            Some(bytes) => {
                let value = std::str::from_utf8(&bytes)
                    .map_err(|e| PulseError::StorageError(e.to_string()))?;
                let parsed = value
                    .parse::<u64>()
                    .map_err(|e| PulseError::StorageError(e.to_string()))?;
                Ok(Some(parsed))
            }
            None => Ok(None),
        }
    }

    /// Atomically replace the persisted snapshot and accepted block table with
    /// one verified retained set. Callers must hold the chain mutation lock.
    pub fn commit_compact_prune(
        &self,
        compact_state: &ChainState,
        retained_hashes: &BTreeSet<Hash>,
        expected_generation: u64,
    ) -> Result<usize, PulseError> {
        self.commit_compact_prune_with_write(
            compact_state,
            retained_hashes,
            expected_generation,
            |db, batch| {
                db.write(batch)
                    .map_err(|e| PulseError::StorageError(e.to_string()))
            },
        )
    }

    fn commit_compact_prune_with_write<F>(
        &self,
        compact_state: &ChainState,
        retained_hashes: &BTreeSet<Hash>,
        expected_generation: u64,
        write_batch: F,
    ) -> Result<usize, PulseError>
    where
        F: FnOnce(&Arc<DB>, WriteBatch) -> Result<(), PulseError>,
    {
        let _write_guard = self.storage_write_guard()?;
        let current_generation = self.accepted_storage_generation()?;
        if current_generation != expected_generation {
            return Err(PulseError::StorageError(format!(
                "accepted storage generation changed during prune: expected {}, found {}",
                expected_generation, current_generation
            )));
        }
        let state_hashes = compact_state
            .dag
            .blocks
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>();
        if &state_hashes != retained_hashes {
            return Err(PulseError::StorageError(format!(
                "compact state retained set has {} hashes but commit requested {}",
                state_hashes.len(),
                retained_hashes.len()
            )));
        }

        let blocks_cf = self
            .db
            .cf_handle(ACCEPTED_BLOCKS_CF)
            .ok_or_else(|| PulseError::StorageError("missing cf accepted blocks".into()))?;
        let meta_cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| PulseError::StorageError("missing cf meta".into()))?;
        let persisted_blocks = self.list_blocks()?;
        let persisted_hashes = persisted_blocks
            .iter()
            .map(|block| block.hash.clone())
            .collect::<BTreeSet<_>>();
        let missing = retained_hashes
            .difference(&persisted_hashes)
            .cloned()
            .collect::<Vec<_>>();
        if !missing.is_empty() {
            return Err(PulseError::StorageError(format!(
                "compact prune retained hashes are absent from accepted storage: {}",
                missing.join(",")
            )));
        }

        let mut batch = WriteBatch::default();
        let mut removed = 0usize;
        for block in persisted_blocks {
            if !retained_hashes.contains(&block.hash) {
                batch.delete_cf(&blocks_cf, block.hash.as_bytes());
                removed = removed.saturating_add(1);
            }
        }
        self.stage_accepted_storage_generation_advance(&mut batch, &meta_cf)?;
        self.stage_chain_state_snapshot(&mut batch, &meta_cf, compact_state)?;
        write_batch(&self.db, batch)?;
        Ok(removed)
    }

    pub fn prune_blocks_below_height(&self, keep_from_height: u64) -> Result<usize, PulseError> {
        let _write_guard = self.storage_write_guard()?;
        let cf = self
            .db
            .cf_handle(ACCEPTED_BLOCKS_CF)
            .ok_or_else(|| PulseError::StorageError("missing cf accepted blocks".into()))?;
        let blocks = self.list_blocks()?;
        let mut removed = 0usize;
        for block in blocks {
            if block.header.height < keep_from_height {
                self.db
                    .delete_cf(cf, block.hash.as_bytes())
                    .map_err(|e| PulseError::StorageError(e.to_string()))?;
                removed += 1;
            }
        }
        Ok(removed)
    }

    pub fn retained_set_report(
        &self,
        state: &ChainState,
        prune_boundary_height: u64,
    ) -> Result<RetainedSetReport, PulseError> {
        let storage_blocks = self.list_blocks()?;
        let storage_hashes = storage_blocks
            .iter()
            .map(|block| block.hash.clone())
            .collect::<BTreeSet<_>>();
        let finality_window = state
            .dag
            .blocks
            .values()
            .filter(|block| block.header.height >= prune_boundary_height)
            .map(|block| block.hash.clone())
            .collect::<BTreeSet<_>>();
        let selected = state
            .dag
            .selected_chain
            .iter()
            .filter(|hash| finality_window.contains(*hash))
            .cloned()
            .collect::<BTreeSet<_>>();
        let side_dag = finality_window
            .difference(&selected)
            .cloned()
            .collect::<BTreeSet<_>>();
        let mut parent_closure = BTreeSet::new();
        let mut stack = finality_window.iter().cloned().collect::<Vec<_>>();
        while let Some(hash) = stack.pop() {
            if !parent_closure.insert(hash.clone()) {
                continue;
            }
            if let Some(block) = state.dag.blocks.get(&hash) {
                for parent in &block.header.parents {
                    if let Some(parent_block) = state.dag.blocks.get(parent) {
                        parent_closure.insert(parent.clone());
                        if parent_block.header.height >= prune_boundary_height {
                            stack.push(parent.clone());
                        }
                    }
                }
            }
        }
        let retained_memory_hashes = finality_window
            .union(&parent_closure)
            .cloned()
            .collect::<BTreeSet<_>>();
        let retained_storage_hashes = storage_hashes
            .intersection(&retained_memory_hashes)
            .cloned()
            .collect::<BTreeSet<_>>();
        let historical_blocks_eligible_for_deletion = state
            .dag
            .blocks
            .values()
            .filter(|block| {
                block.header.height < prune_boundary_height
                    && !retained_memory_hashes.contains(&block.hash)
            })
            .map(|block| block.hash.clone())
            .collect::<Vec<_>>();
        Ok(RetainedSetReport {
            prune_boundary_height,
            blocks_considered_total: storage_blocks.len(),
            blocks_pruned_total: historical_blocks_eligible_for_deletion
                .iter()
                .filter(|hash| !storage_hashes.contains(*hash))
                .count(),
            selected_blocks_retained: selected.len(),
            side_dag_blocks_retained: side_dag.len(),
            parent_closure_blocks_retained: parent_closure.difference(&finality_window).count(),
            finality_window_blocks_retained: finality_window.len(),
            retained_storage_hash_digest: retained_hash_digest(&retained_storage_hashes),
            retained_memory_hash_digest: retained_hash_digest(&retained_memory_hashes),
            storage_only_retained_hashes: retained_storage_hashes
                .difference(&retained_memory_hashes)
                .cloned()
                .collect(),
            memory_only_retained_hashes: retained_memory_hashes
                .difference(&retained_storage_hashes)
                .cloned()
                .collect(),
            historical_blocks_eligible_for_deletion,
        })
    }

    pub fn prune_blocks_with_retained_set(
        &self,
        state: &ChainState,
        prune_boundary_height: u64,
    ) -> Result<RetainedSetReport, PulseError> {
        let _write_guard = self.storage_write_guard()?;
        let before = self.retained_set_report(state, prune_boundary_height)?;
        let cf = self
            .db
            .cf_handle(ACCEPTED_BLOCKS_CF)
            .ok_or_else(|| PulseError::StorageError("missing cf accepted blocks".into()))?;
        let mut pruned = 0usize;
        for hash in &before.historical_blocks_eligible_for_deletion {
            if self.get_block(hash)?.is_some() {
                self.db
                    .delete_cf(cf, hash.as_bytes())
                    .map_err(|e| PulseError::StorageError(e.to_string()))?;
                pruned += 1;
            }
        }
        let mut after = self.retained_set_report(state, prune_boundary_height)?;
        after.blocks_pruned_total = pruned;
        Ok(after)
    }

    pub fn append_runtime_event(
        &self,
        level: &str,
        kind: &str,
        message: &str,
    ) -> Result<RuntimeEvent, PulseError> {
        let cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| PulseError::StorageError("missing cf meta".into()))?;
        let timestamp_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let unique_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let event = RuntimeEvent {
            timestamp_unix,
            level: level.to_string(),
            kind: kind.to_string(),
            message: message.to_string(),
        };
        let key = format!("{}{:020}", RUNTIME_EVENT_PREFIX, unique_nanos);
        let value =
            serde_json::to_vec(&event).map_err(|e| PulseError::StorageError(e.to_string()))?;
        let write_guard = self.storage_write_guard()?;
        self.db
            .put_cf(cf, key.as_bytes(), value)
            .map_err(|e| PulseError::StorageError(e.to_string()))?;
        drop(write_guard);
        let _ = self.prune_runtime_events(2_000);
        Ok(event)
    }

    pub fn prune_runtime_events(&self, max_events: usize) -> Result<usize, PulseError> {
        let _write_guard = self.storage_write_guard()?;
        let cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| PulseError::StorageError("missing cf meta".into()))?;
        let iter = self.db.iterator_cf(cf, rocksdb::IteratorMode::Start);
        let mut keys = Vec::new();
        for item in iter {
            let (key, _) = item.map_err(|e| PulseError::StorageError(e.to_string()))?;
            if let Ok(key_str) = std::str::from_utf8(&key) {
                if key_str.starts_with(RUNTIME_EVENT_PREFIX) {
                    keys.push(key.to_vec());
                }
            }
        }
        if keys.len() <= max_events {
            return Ok(0);
        }
        let to_delete = keys.len() - max_events;
        for key in keys.into_iter().take(to_delete) {
            self.db
                .delete_cf(cf, key)
                .map_err(|e| PulseError::StorageError(e.to_string()))?;
        }
        Ok(to_delete)
    }

    pub fn list_runtime_events(&self, limit: usize) -> Result<Vec<RuntimeEvent>, PulseError> {
        let cf = self
            .db
            .cf_handle("meta")
            .ok_or_else(|| PulseError::StorageError("missing cf meta".into()))?;
        let iter = self.db.iterator_cf(cf, rocksdb::IteratorMode::Start);
        let mut events = Vec::new();
        for item in iter {
            let (key, value) = item.map_err(|e| PulseError::StorageError(e.to_string()))?;
            if let Ok(key_str) = std::str::from_utf8(&key) {
                if key_str.starts_with(RUNTIME_EVENT_PREFIX) {
                    let event: RuntimeEvent = serde_json::from_slice(&value)
                        .map_err(|e| PulseError::StorageError(e.to_string()))?;
                    events.push(event);
                }
            }
        }
        events.sort_by_key(|e| e.timestamp_unix);
        if events.len() > limit {
            events = events.split_off(events.len() - limit);
        }
        Ok(events)
    }

    pub fn contract_namespaces_ready(&self) -> bool {
        self.db.cf_handle("contracts_meta").is_some()
            && self.db.cf_handle("contracts_storage").is_some()
            && self.db.cf_handle("contracts_receipts").is_some()
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

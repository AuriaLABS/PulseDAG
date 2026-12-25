use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex, OnceLock,
    },
    time::{SystemTime, UNIX_EPOCH},
};

use crate::{
    api::{ApiResponse, GetBlockTemplateRequest, RpcStateLike},
    handlers::pow_metrics::PowMetricsData,
};
use axum::{extract::State, Json};
use pulsedag_core::{
    build_candidate_block, build_coinbase_transaction, consensus_difficulty_snapshot,
    pow::{target_from_bits, target_hex},
    pow_preimage_bytes, preferred_tip_hash, refresh_block_consensus_ids_with_state,
    state::ChainState,
};
use pulsedag_p2p::mode_connected_peers_are_real_network;
use sha3::{Digest, Keccak256};
use tracing::info;

#[derive(Debug, serde::Serialize, serde::Deserialize, Clone)]
pub struct StoredMiningTemplate {
    #[serde(default)]
    pub protocol_identity_fingerprint: String,
    #[serde(default = "default_mining_protocol_version")]
    pub protocol_version: u32,
    pub template_id: String,
    pub miner_address: String,
    pub selected_tip: Option<String>,
    pub parent_hashes: Vec<String>,
    pub height: u64,
    pub difficulty: u32,
    pub created_at_unix: u64,
    pub target_u64: u64,
    #[serde(default)]
    pub mempool_fingerprint: String,
    #[serde(default)]
    pub mempool_tx_count: usize,
    #[serde(default)]
    pub expires_at_unix: u64,
    #[serde(default)]
    pub template_txids: Vec<String>,
    #[serde(default)]
    pub merkle_root: String,
    #[serde(default)]
    pub template_selected_parent: Option<String>,
    #[serde(default)]
    pub template_parent_count: usize,
    #[serde(default)]
    pub template_blue_score: u64,
    #[serde(default)]
    pub template_merge_set_size: usize,
    #[serde(default)]
    pub template_parallel_parents_enabled: bool,
    #[serde(default)]
    pub template_parallel_parent_exclusion_reasons: Vec<String>,
    #[serde(default)]
    pub duplicate_tx_filtered: u64,
}

#[derive(Debug, serde::Serialize)]
pub struct MiningTemplateData {
    pub protocol_version: u32,
    pub mode: String,
    pub algorithm: String,
    pub pow_engine: String,
    pub miner_address: String,
    pub template_id: String,
    pub selected_tip: Option<String>,
    pub parent_tips: Vec<String>,
    pub created_at_unix: u64,
    pub expires_at_unix: u64,
    pub freshness_ttl_secs: u64,
    pub freshness_grace_secs: u64,
    pub block: pulsedag_core::types::Block,
    pub target_u64: u64,
    pub target_hex: String,
    pub bits: u32,
    pub difficulty: u32,
    pub compact_target: u32,
    pub network_id: String,
    pub nonce_range: String,
    pub timestamp_min_unix: u64,
    pub timestamp_max_unix: u64,
    pub next_height: u64,
    pub blue_score: u64,
    pub mempool_tx_count: usize,
    pub metrics_hint: PowMetricsData,
    pub pow_preimage_hex: String,
    pub pre_pow_hash: String,
    pub pow_preimage_nonce_offset: usize,
    pub pow_header_preimage_version: u8,
    pub mutable_header_fields: Vec<String>,
    pub template_selected_parent: Option<String>,
    pub template_parent_count: usize,
    pub template_blue_score: u64,
    pub template_merge_set_size: usize,
    pub template_parallel_parents_enabled: bool,
    pub template_parallel_parent_exclusion_reasons: Vec<String>,
    pub duplicate_tx_filtered: u64,
    pub duplicate_tx_filtered_total: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TemplateLifecycleState {
    pub height: u64,
    pub parent_hashes: Vec<String>,
    pub selected_tip: Option<String>,
    pub difficulty: u32,
    pub target_u64: u64,
    pub mempool_fingerprint: String,
    pub mempool_tx_count: usize,
    pub duplicate_tx_filtered: u64,
    pub parallel_parents_enabled: bool,
    pub parallel_parent_exclusion_reasons: Vec<String>,
}

pub(crate) const MINING_PROTOCOL_VERSION: u32 = 1;

fn default_mining_protocol_version() -> u32 {
    MINING_PROTOCOL_VERSION
}
pub(crate) const TEMPLATE_TTL_SECS: u64 = 30;
pub(crate) const TEMPLATE_FRESHNESS_GRACE_SECS: u64 = 2;
const POW_NONCE_OFFSET: usize = 1 + 4;
const MAX_STORED_MINING_TEMPLATES: usize = 1_024;
const TEMPLATE_STORE_GC_INTERVAL: u64 = 32;
static TEMPLATE_STORE_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
static TEMPLATE_STORE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn template_store_lock() -> &'static Mutex<()> {
    TEMPLATE_STORE_LOCK.get_or_init(|| Mutex::new(()))
}

pub(crate) fn template_freshness_window(
    created_at_unix: u64,
    expires_at_unix: u64,
) -> (u64, u64, u64) {
    let expiry = if expires_at_unix == 0 {
        created_at_unix.saturating_add(TEMPLATE_TTL_SECS)
    } else {
        expires_at_unix
    };
    let hard_expiry = expiry.saturating_add(TEMPLATE_FRESHNESS_GRACE_SECS);
    (created_at_unix, expiry, hard_expiry)
}

fn invalidation_reason_codes(
    previous: &StoredMiningTemplate,
    lifecycle: &TemplateLifecycleState,
    now_unix: u64,
) -> Vec<&'static str> {
    let mut reasons = Vec::new();
    if previous.height != lifecycle.height {
        reasons.push("height_advanced");
    }
    if previous.parent_hashes != lifecycle.parent_hashes {
        reasons.push("parent_set_changed");
    }
    if previous.selected_tip != lifecycle.selected_tip {
        reasons.push("selected_tip_changed");
    }
    if previous.difficulty != lifecycle.difficulty || previous.target_u64 != lifecycle.target_u64 {
        reasons.push("difficulty_or_target_changed");
    }
    if previous.mempool_fingerprint != lifecycle.mempool_fingerprint {
        reasons.push("mempool_fingerprint_changed");
    }
    let (_, _, hard_expiry) =
        template_freshness_window(previous.created_at_unix, previous.expires_at_unix);
    if now_unix > hard_expiry {
        reasons.push("freshness_window_elapsed");
    }
    reasons
}

fn parent_confirmed_txids(chain: &ChainState, parents: &[String]) -> HashSet<String> {
    parents
        .iter()
        .filter_map(|parent| chain.dag.blocks.get(parent))
        .flat_map(|block| block.transactions.iter().skip(1).map(|tx| tx.txid.clone()))
        .collect()
}

/// The block a legacy template's transaction selection is sized against:
/// the candidate with only `coinbase_txs`, using the final 64-character state
/// root that `refresh_block_consensus_ids_with_state` writes later, so the
/// selected block cannot exceed the budget after finalization.
fn legacy_template_selection_base(
    parents: &[String],
    height: u64,
    difficulty: u32,
    coinbase_txs: &[pulsedag_core::types::Transaction],
) -> pulsedag_core::types::Block {
    let mut base =
        build_candidate_block(parents.to_vec(), height, difficulty, coinbase_txs.to_vec());
    base.header.state_root = "0".repeat(64);
    base
}

fn template_ordered_transactions(
    chain: &ChainState,
    parents: &[String],
) -> (Vec<pulsedag_core::types::Transaction>, u64) {
    let parent_txids = parent_confirmed_txids(chain, parents);
    let mut duplicate_tx_filtered = 0u64;
    let mut txs = chain
        .mempool
        .transactions
        .iter()
        .filter_map(|(txid, tx)| {
            if parent_txids.contains(txid) {
                duplicate_tx_filtered = duplicate_tx_filtered.saturating_add(1);
                None
            } else {
                Some((txid.clone(), tx.clone()))
            }
        })
        .collect::<HashMap<_, _>>();
    let mut remaining_parents = HashMap::<String, usize>::new();
    let mut children = HashMap::<String, Vec<String>>::new();

    for (txid, tx) in &txs {
        let mut parent_count = 0usize;
        for input in &tx.inputs {
            if txs.contains_key(&input.previous_output.txid) {
                parent_count = parent_count.saturating_add(1);
                children
                    .entry(input.previous_output.txid.clone())
                    .or_default()
                    .push(txid.clone());
            }
        }
        remaining_parents.insert(txid.clone(), parent_count);
    }

    let mut ready = BTreeSet::<(u64, String)>::new();
    for (txid, count) in &remaining_parents {
        if *count == 0 {
            let first_seen = chain
                .mempool
                .first_seen
                .get(txid)
                .copied()
                .unwrap_or(u64::MAX);
            ready.insert((first_seen, txid.clone()));
        }
    }

    let mut ordered = Vec::with_capacity(txs.len());
    while let Some((_, txid)) = ready.pop_first() {
        let Some(tx) = txs.remove(&txid) else {
            continue;
        };
        ordered.push(tx);
        if let Some(kids) = children.get(&txid) {
            for child in kids {
                if let Some(parent_count) = remaining_parents.get_mut(child) {
                    *parent_count = parent_count.saturating_sub(1);
                    if *parent_count == 0 {
                        let first_seen = chain
                            .mempool
                            .first_seen
                            .get(child)
                            .copied()
                            .unwrap_or(u64::MAX);
                        ready.insert((first_seen, child.clone()));
                    }
                }
            }
        }
    }

    if !txs.is_empty() {
        let mut fallback = txs.into_values().collect::<Vec<_>>();
        fallback.sort_by_key(|tx| {
            (
                chain
                    .mempool
                    .first_seen
                    .get(&tx.txid)
                    .copied()
                    .unwrap_or(u64::MAX),
                tx.txid.clone(),
            )
        });
        ordered.extend(fallback);
    }

    (ordered, duplicate_tx_filtered)
}

fn experimental_parallel_parents_enabled() -> bool {
    std::env::var("PULSEDAG_EXPERIMENTAL_PARALLEL_PARENTS")
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

pub(crate) fn current_template_state(chain: &ChainState) -> TemplateLifecycleState {
    let height = chain.dag.best_height + 1;
    let selected_tip = preferred_tip_hash(chain);
    let experimental_parallel = experimental_parallel_parents_enabled();
    let ghostdag_dev = chain.dag.consensus_mode == pulsedag_core::ConsensusMode::GhostdagDev;
    let parallel_parents_enabled = ghostdag_dev && experimental_parallel;
    let mut parallel_parent_exclusion_reasons = Vec::new();
    if !ghostdag_dev {
        parallel_parent_exclusion_reasons.push("consensus_mode_not_ghostdag_dev".to_string());
    }
    if !experimental_parallel {
        parallel_parent_exclusion_reasons
            .push("experimental_parallel_parents_flag_disabled".to_string());
    }
    let mut parent_hashes = selected_tip.iter().cloned().collect::<Vec<_>>();
    if parallel_parents_enabled {
        for tip in pulsedag_core::sorted_tip_hashes(chain) {
            if selected_tip.as_ref() == Some(&tip) {
                continue;
            }
            if parent_hashes.len() >= chain.dag.merge_set_k.saturating_add(1) {
                parallel_parent_exclusion_reasons.push("merge_set_k_limit_reached".to_string());
                break;
            }
            parent_hashes.push(tip);
        }
    }
    let snapshot = consensus_difficulty_snapshot(chain);
    let difficulty = snapshot.expected_difficulty;
    let target_u64 = snapshot.expected_target_u64;
    let mut tx_ids = chain
        .mempool
        .transactions
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    tx_ids.sort();
    let duplicate_tx_filtered = parent_confirmed_txids(chain, &parent_hashes)
        .into_iter()
        .filter(|txid| chain.mempool.transactions.contains_key(txid))
        .count() as u64;
    let mempool_tx_count = tx_ids.len().saturating_sub(duplicate_tx_filtered as usize);
    let mempool_fingerprint = format!("{mempool_tx_count}:{}", tx_ids.join(","));

    TemplateLifecycleState {
        height,
        parent_hashes,
        selected_tip,
        difficulty,
        target_u64,
        mempool_fingerprint,
        mempool_tx_count,
        duplicate_tx_filtered,
        parallel_parents_enabled,
        parallel_parent_exclusion_reasons,
    }
}

pub(crate) fn template_id_for_state(state: &TemplateLifecycleState) -> String {
    format!(
        "{}:{}:{}:{}:{}:{}",
        state.height,
        state.parent_hashes.join(","),
        state
            .selected_tip
            .clone()
            .unwrap_or_else(|| "-".to_string()),
        state.difficulty,
        state.target_u64,
        state.mempool_fingerprint
    )
}

pub(crate) fn template_id_for_work(state: &TemplateLifecycleState, block_hash: &str) -> String {
    let lifecycle_id = template_id_for_state(state);
    let digest = Keccak256::digest(format!("{lifecycle_id}|{block_hash}").as_bytes());
    format!("v1-work-{}", hex::encode(digest))
}

pub(crate) fn template_id_matches_lifecycle(
    template_id: &str,
    state: &TemplateLifecycleState,
) -> bool {
    template_id == template_id_for_state(state)
        || (template_id.len() == 72 && template_id.starts_with("v1-work-"))
}

fn template_store_entry_count(dir: &Path) -> usize {
    fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().extension().and_then(|value| value.to_str()) == Some("json"))
        .count()
}

fn prune_template_store(dir: &Path, now_unix: u64, keep_limit: usize) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0usize;
    let mut retained = Vec::<(u64, String, PathBuf)>::new();

    for entry in entries.flatten() {
        let path = entry.path();
        let extension = path.extension().and_then(|value| value.to_str());
        if extension == Some("tmp") {
            if fs::remove_file(&path).is_ok() {
                removed = removed.saturating_add(1);
            }
            continue;
        }
        if extension != Some("json") {
            continue;
        }
        let stored = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<StoredMiningTemplate>(&bytes).ok());
        let Some(stored) = stored else {
            if fs::remove_file(&path).is_ok() {
                removed = removed.saturating_add(1);
            }
            continue;
        };
        let (_, _, hard_expiry) =
            template_freshness_window(stored.created_at_unix, stored.expires_at_unix);
        if now_unix > hard_expiry {
            if fs::remove_file(&path).is_ok() {
                removed = removed.saturating_add(1);
            }
            continue;
        }
        retained.push((stored.created_at_unix, stored.template_id, path));
    }

    retained.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    let excess = retained.len().saturating_sub(keep_limit);
    for (_, _, path) in retained.into_iter().take(excess) {
        if fs::remove_file(path).is_ok() {
            removed = removed.saturating_add(1);
        }
    }
    removed
}

fn store_template_in_dir_at(
    dir: &Path,
    record: &StoredMiningTemplate,
    max_entries: usize,
    now_unix: u64,
    force_gc: bool,
) -> usize {
    if max_entries == 0 || fs::create_dir_all(dir).is_err() {
        return 0;
    }
    let filename = format!("{}.json", sanitize(&record.template_id));
    let path = dir.join(&filename);
    let unique = TEMPLATE_STORE_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let reserve_slot = usize::from(!path.exists());
    let existing_count = template_store_entry_count(dir);
    let should_gc = force_gc
        || unique.is_multiple_of(TEMPLATE_STORE_GC_INTERVAL)
        || existing_count.saturating_add(reserve_slot) > max_entries;
    let removed = if should_gc {
        prune_template_store(dir, now_unix, max_entries.saturating_sub(reserve_slot))
    } else {
        0
    };
    let tmp_path = dir.join(format!(".{filename}.{}.{}.tmp", std::process::id(), unique));
    let bytes = serde_json::to_vec_pretty(record).unwrap_or_default();
    if fs::write(&tmp_path, bytes).is_ok() {
        if fs::rename(&tmp_path, &path).is_err() {
            let _ = fs::remove_file(&path);
            let _ = fs::rename(&tmp_path, &path);
        }
    } else {
        let _ = fs::remove_file(&tmp_path);
    }
    removed
}

fn load_template_from_dir(dir: &Path, template_id: &str) -> Option<StoredMiningTemplate> {
    let path = dir.join(format!("{}.json", sanitize(template_id)));
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice::<StoredMiningTemplate>(&bytes).ok()
}

#[cfg(not(test))]
fn with_template_dir<T>(action: impl FnOnce(&Path) -> T) -> T {
    action(Path::new("./data/mining_templates"))
}

// The first write may prune existing files. Keep unit tests on real disk
// without sharing a working directory or changing the process-wide cwd.
#[cfg(test)]
fn with_template_dir<T>(action: impl FnOnce(&Path) -> T) -> T {
    thread_local! {
        static DIRECTORY: tempfile::TempDir =
            tempfile::tempdir().expect("create isolated RPC template directory");
    }
    DIRECTORY.with(|dir| action(dir.path()))
}

pub(crate) fn store_template(record: &StoredMiningTemplate) {
    let _guard = template_store_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    with_template_dir(|dir| {
        store_template_in_dir_at(dir, record, MAX_STORED_MINING_TEMPLATES, now_unix, false);
    });
}

pub(crate) fn load_template(template_id: &str) -> Option<StoredMiningTemplate> {
    let _guard = template_store_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    with_template_dir(|dir| load_template_from_dir(dir, template_id))
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

async fn mining_template_unavailable_reason<S: RpcStateLike>(state: &S) -> Option<String> {
    {
        let runtime_handle = state.runtime();
        let runtime = runtime_handle.read().await;
        if matches!(
            runtime.sync_state.as_str(),
            "missing_parent" | "missing_parent_recovery" | "orphan_recovery"
        ) || runtime.pending_missing_parents > 0
            || runtime.orphan_backlog_waiting_missing_parent > 0
        {
            return Some(format!(
                "mining template unavailable while sync_state={} missing_parent/orphan recovery is active ({})",
                runtime.sync_state,
                crate::api::recovery_readiness_detail(&runtime)
            ));
        }
        if runtime.sync_state == "degraded" || runtime.sync_pipeline.last_error.is_some() {
            return Some(format!(
                "mining template unavailable while readiness snapshot is degraded: sync_state={}",
                runtime.sync_state
            ));
        }
    }
    let status = state.p2p()?.status().ok()?;
    (status.runtime_started
        && mode_connected_peers_are_real_network(&status.mode)
        && status.connected_peers.is_empty()
        && (!status.bootnodes_configured.is_empty() || !status.listening.is_empty()))
    .then(|| {
        format!(
            "mining template unavailable while p2p is enabled with peer_count=0; diagnostics={}",
            status.asymmetric_connectivity_diagnostics.join("|")
        )
    })
}

pub async fn post_mining_template<S: RpcStateLike>(
    State(state): State<S>,
    Json(req): Json<GetBlockTemplateRequest>,
) -> Json<ApiResponse<MiningTemplateData>> {
    if let Some(reason) = mining_template_unavailable_reason(&state).await {
        return Json(ApiResponse::err("MINING_TEMPLATE_UNAVAILABLE", reason));
    }
    let chain_handle = state.chain();
    let chain = chain_handle.read().await;
    let snapshot = consensus_difficulty_snapshot(&chain);
    let lifecycle = current_template_state(&chain);
    let height = lifecycle.height;
    let parents = lifecycle.parent_hashes.clone();
    let reward = 50;
    let selected_tip = lifecycle.selected_tip.clone();
    let created_at_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let expires_at_unix = created_at_unix + TEMPLATE_TTL_SECS;

    let mut txs = vec![build_coinbase_transaction(
        &req.miner_address,
        reward,
        height,
    )];
    let (ordered_txs, duplicate_tx_filtered) = template_ordered_transactions(&chain, &parents);
    let header_difficulty = lifecycle.difficulty;
    // Select the dependency-ordered transactions that fit the block-size
    // budget (#1683); the rest stays in the mempool. On the legacy v1 path
    // the budget is local mining policy, not a consensus rule: it keeps
    // locally built blocks within the gossip transport limit. Size the
    // base with the final 64-character state root, which
    // refresh_block_consensus_ids_with_state writes later.
    let base = legacy_template_selection_base(&parents, height, header_difficulty, &txs);
    if let Err(e) = pulsedag_core::block_size::validate_block_size_budget(&base) {
        return Json(ApiResponse::err("INVALID_TEMPLATE_BASE", e.to_string()));
    }
    let mut block = base;
    let merge_classification = pulsedag_core::classify_merge_set(&block, &chain);
    let result = if chain.dag.consensus_mode.ghostdag_metadata_active() {
        pulsedag_core::mining::finalize_ghostdag_dev_template(&mut block, &chain, &ordered_txs)
    } else {
        txs.extend(pulsedag_core::block_size::select_within_block_budget(
            &block,
            &ordered_txs,
        ));
        block = build_candidate_block(parents.clone(), height, header_difficulty, txs);
        block.header.blue_score = merge_classification.blue_score;
        refresh_block_consensus_ids_with_state(&mut block, &chain)
    };
    if let Err(e) = result {
        return Json(ApiResponse::err("STATE_ROOT_ERROR", e.to_string()));
    }
    let template_id = template_id_for_work(&lifecycle, &block.hash);
    let target_u64 = lifecycle.target_u64;
    let canonical_target_hex = target_hex(&target_from_bits(header_difficulty));
    let compact_target = header_difficulty;
    let template_txids = block
        .transactions
        .iter()
        .map(|tx| tx.txid.clone())
        .collect::<Vec<_>>();
    let pow_preimage = pow_preimage_bytes(&block.header);
    let pow_preimage_hex = hex::encode(&pow_preimage);
    let pre_pow_hash = hex::encode(Keccak256::digest(&pow_preimage));
    let parent_tips = block.header.parents.clone();
    let template_parent_count = parent_tips.len();
    let template_blue_score = block.header.blue_score;
    let template_merge_set_size = merge_classification.diagnostics.merge_set_size;

    store_template(&StoredMiningTemplate {
        protocol_identity_fingerprint: String::new(),
        protocol_version: MINING_PROTOCOL_VERSION,
        template_id: template_id.clone(),
        miner_address: req.miner_address.clone(),
        selected_tip: selected_tip.clone(),
        parent_hashes: parents,
        height,
        difficulty: header_difficulty,
        created_at_unix,
        target_u64,
        mempool_fingerprint: lifecycle.mempool_fingerprint.clone(),
        mempool_tx_count: lifecycle.mempool_tx_count,
        expires_at_unix,
        template_txids: template_txids.clone(),
        merkle_root: block.header.merkle_root.clone(),
        template_selected_parent: merge_classification.selected_parent.clone(),
        template_parent_count,
        template_blue_score,
        template_merge_set_size,
        template_parallel_parents_enabled: lifecycle.parallel_parents_enabled,
        template_parallel_parent_exclusion_reasons: lifecycle
            .parallel_parent_exclusion_reasons
            .clone(),
        duplicate_tx_filtered,
    });
    {
        let runtime_handle = state.runtime();
        let mut runtime = runtime_handle.write().await;
        runtime.external_mining_templates_emitted =
            runtime.external_mining_templates_emitted.saturating_add(1);
        runtime.template_selected_parent = merge_classification.selected_parent.clone();
        runtime.template_parent_count = template_parent_count as u64;
        runtime.template_blue_score = template_blue_score;
        runtime.template_merge_set_size = template_merge_set_size as u64;
        runtime.template_parallel_parents_enabled = lifecycle.parallel_parents_enabled;
        runtime.template_parallel_parent_exclusion_reasons =
            lifecycle.parallel_parent_exclusion_reasons.clone();
        runtime.duplicate_tx_filtered_total = runtime
            .duplicate_tx_filtered_total
            .saturating_add(duplicate_tx_filtered);
        if runtime
            .external_mining_last_template_id
            .as_ref()
            .is_some_and(|last| last != &template_id)
        {
            let previous_template_id = runtime
                .external_mining_last_template_id
                .clone()
                .unwrap_or_default();
            let reason_codes = load_template(&previous_template_id)
                .map(|stored| invalidation_reason_codes(&stored, &lifecycle, created_at_unix))
                .unwrap_or_else(|| vec!["previous_template_unavailable"]);
            if !reason_codes.is_empty() {
                runtime.external_mining_templates_invalidated = runtime
                    .external_mining_templates_invalidated
                    .saturating_add(1);
                runtime.external_mining_stale_work_detected = runtime
                    .external_mining_stale_work_detected
                    .saturating_add(1);
                let _ = state.storage().append_runtime_event(
                    "warn",
                    "external_mining_template_invalidated",
                    &format!(
                        "previous={} current={} reason_codes={}",
                        previous_template_id,
                        template_id,
                        reason_codes.join(",")
                    ),
                );
            }
        }
        runtime.external_mining_last_template_id = Some(template_id.clone());
        runtime.pulsedag_mining_templates_total =
            runtime.pulsedag_mining_templates_total.saturating_add(1);
    }
    info!(template_id = %template_id, height, selected_tip = ?selected_tip, tx_count = template_txids.len(), "mining template created");
    let _ = state.storage().append_runtime_event(
        "info",
        "external_mining_template_emitted",
        &format!(
            "template_id={} height={} expires_at_unix={} miner={}",
            template_id, height, expires_at_unix, req.miner_address
        ),
    );

    let engine = pulsedag_core::canonical_pow_engine();
    let metrics_hint = PowMetricsData {
        algorithm: engine.algorithm_name().to_string(),
        best_height: chain.dag.best_height,
        window_size: snapshot.policy.window_size,
        observed_block_count: snapshot.observed_block_count,
        avg_block_interval_secs: snapshot.avg_block_interval_secs,
        suggested_difficulty: u64::from(snapshot.expected_difficulty),
        target_u64,
        target_block_interval_secs: snapshot.target_block_interval_secs,
        retarget_multiplier_bps: snapshot.retarget_multiplier_bps,
        notes: vec!["Mining template uses centralized runtime retarget policy".to_string()],
    };

    let blue_score = template_blue_score;

    Json(ApiResponse::ok(MiningTemplateData {
        protocol_version: MINING_PROTOCOL_VERSION,
        mode: "external-miner-template".to_string(),
        algorithm: engine.algorithm_name().to_string(),
        pow_engine: engine.engine_name().to_string(),
        miner_address: req.miner_address,
        template_id,
        selected_tip,
        parent_tips,
        created_at_unix,
        expires_at_unix,
        freshness_ttl_secs: TEMPLATE_TTL_SECS,
        freshness_grace_secs: TEMPLATE_FRESHNESS_GRACE_SECS,
        block,
        target_u64,
        target_hex: canonical_target_hex,
        bits: compact_target,
        difficulty: header_difficulty,
        compact_target,
        network_id: chain.chain_id.clone(),
        nonce_range: "0..=18446744073709551615".to_string(),
        timestamp_min_unix: created_at_unix.saturating_sub(1),
        timestamp_max_unix: expires_at_unix.saturating_add(TEMPLATE_FRESHNESS_GRACE_SECS),
        next_height: height,
        blue_score,
        mempool_tx_count: lifecycle.mempool_tx_count,
        metrics_hint,
        pow_preimage_hex,
        pre_pow_hash,
        pow_preimage_nonce_offset: POW_NONCE_OFFSET,
        pow_header_preimage_version: pulsedag_core::POW_HEADER_PREIMAGE_VERSION,
        mutable_header_fields: vec!["nonce".to_string()],
        template_selected_parent: merge_classification.selected_parent,
        template_parent_count,
        template_blue_score: blue_score,
        template_merge_set_size,
        template_parallel_parents_enabled: lifecycle.parallel_parents_enabled,
        template_parallel_parent_exclusion_reasons: lifecycle.parallel_parent_exclusion_reasons,
        duplicate_tx_filtered,
        duplicate_tx_filtered_total: {
            let runtime_handle = state.runtime();
            let duplicate_tx_filtered_total =
                runtime_handle.read().await.duplicate_tx_filtered_total;
            duplicate_tx_filtered_total
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::{
        current_template_state, legacy_template_selection_base, load_template,
        load_template_from_dir, mining_template_unavailable_reason, post_mining_template,
        store_template_in_dir_at, template_freshness_window, template_id_for_state,
        template_id_for_work, template_ordered_transactions, StoredMiningTemplate,
        TEMPLATE_FRESHNESS_GRACE_SECS, TEMPLATE_TTL_SECS,
    };
    use crate::api::{GetBlockTemplateRequest, NodeRuntimeStats, RpcStateLike};
    use axum::{extract::State, Json};
    use pulsedag_core::{
        genesis::init_chain_state,
        state::{ChainState, SelectedParentPolicy},
        types::{Block, BlockHeader, OutPoint, Transaction, TxInput, TxOutput},
        PulseError,
    };
    use pulsedag_p2p::{P2pHandle, P2pStatus, P2P_MODE_LIBP2P_REAL};
    use pulsedag_storage::Storage;
    use std::{
        fs,
        path::PathBuf,
        sync::Arc,
        time::{SystemTime, UNIX_EPOCH},
    };
    use tokio::sync::RwLock;

    #[derive(Clone)]
    struct TestState {
        chain: Arc<RwLock<ChainState>>,
        storage: Arc<Storage>,
        runtime: Arc<RwLock<NodeRuntimeStats>>,
        p2p: Option<Arc<dyn P2pHandle>>,
    }

    impl RpcStateLike for TestState {
        fn chain(&self) -> Arc<RwLock<ChainState>> {
            self.chain.clone()
        }

        fn p2p(&self) -> Option<Arc<dyn P2pHandle>> {
            self.p2p.clone()
        }

        fn storage(&self) -> Arc<Storage> {
            self.storage.clone()
        }

        fn runtime(&self) -> Arc<RwLock<NodeRuntimeStats>> {
            self.runtime.clone()
        }
    }

    #[derive(Clone)]
    struct TestP2pHandle {
        status: P2pStatus,
    }

    impl P2pHandle for TestP2pHandle {
        fn broadcast_transaction(&self, _tx: &Transaction) -> Result<(), PulseError> {
            Ok(())
        }

        fn broadcast_block(&self, _block: &Block) -> Result<(), PulseError> {
            Ok(())
        }

        fn status(&self) -> Result<P2pStatus, PulseError> {
            Ok(self.status.clone())
        }
    }

    fn temp_db_path(name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("pulsedag-{name}-{unique}"))
    }

    fn test_state_with_status(status: P2pStatus) -> TestState {
        let path = temp_db_path("mining-template-connectivity");
        TestState {
            chain: Arc::new(RwLock::new(init_chain_state("testnet-dev".to_string()))),
            storage: Arc::new(Storage::open(path.to_str().unwrap()).unwrap()),
            runtime: Arc::new(RwLock::new(NodeRuntimeStats::default())),
            p2p: Some(Arc::new(TestP2pHandle { status })),
        }
    }

    fn tip_block(hash: &str, height: u64, blue_score: u64, txs: Vec<Transaction>) -> Block {
        Block {
            hash: hash.to_string(),
            header: BlockHeader {
                version: 1,
                parents: vec!["genesis-block".to_string()],
                timestamp: height,
                difficulty: 1,
                nonce: 0,
                merkle_root: format!("merkle-{hash}"),
                state_root: format!("state-{hash}"),
                blue_score,
                height,
            },
            transactions: txs,
        }
    }

    fn non_coinbase_tx(txid: &str, fee: u64) -> Transaction {
        Transaction {
            txid: txid.to_string(),
            version: 1,
            inputs: vec![TxInput {
                previous_output: OutPoint {
                    txid: format!("utxo-{txid}"),
                    index: 0,
                },
                public_key: "pk".to_string(),
                signature: "sig".to_string(),
            }],
            outputs: vec![TxOutput {
                address: "kaspa:qptest".to_string(),
                amount: 1,
            }],
            fee,
            nonce: fee,
        }
    }

    fn stored_template_fixture(
        template_id: &str,
        created_at_unix: u64,
        expires_at_unix: u64,
    ) -> StoredMiningTemplate {
        StoredMiningTemplate {
            protocol_identity_fingerprint: String::new(),
            protocol_version: 1,
            template_id: template_id.to_string(),
            miner_address: "kaspa:qptask29fixture".to_string(),
            selected_tip: Some("genesis-block".to_string()),
            parent_hashes: vec!["genesis-block".to_string()],
            height: 1,
            difficulty: 1,
            created_at_unix,
            target_u64: 1,
            mempool_fingerprint: "0:".to_string(),
            mempool_tx_count: 0,
            expires_at_unix,
            template_txids: Vec::new(),
            merkle_root: String::new(),
            template_selected_parent: Some("genesis-block".to_string()),
            template_parent_count: 1,
            template_blue_score: 0,
            template_merge_set_size: 0,
            template_parallel_parents_enabled: false,
            template_parallel_parent_exclusion_reasons: Vec::new(),
            duplicate_tx_filtered: 0,
        }
    }

    #[test]
    fn parallel_parents_disabled_by_default() {
        let mut chain = init_chain_state("testnet-dev".to_string());
        chain.dag.selected_parent_policy = SelectedParentPolicy::GhostdagInspired;
        chain.dag.tips.clear();
        chain.dag.blocks.insert(
            "lower-blue".to_string(),
            tip_block("lower-blue", 10, 10, vec![]),
        );
        chain.dag.blocks.insert(
            "selected-blue".to_string(),
            tip_block("selected-blue", 9, 20, vec![]),
        );
        chain.dag.tips.insert("lower-blue".to_string());
        chain.dag.tips.insert("selected-blue".to_string());

        let state = current_template_state(&chain);

        assert_eq!(state.selected_tip, Some("selected-blue".to_string()));
        assert_eq!(state.parent_hashes, vec!["selected-blue".to_string()]);
        assert!(!state.parallel_parents_enabled);
        assert!(state
            .parallel_parent_exclusion_reasons
            .contains(&"experimental_parallel_parents_flag_disabled".to_string()));
    }

    #[test]
    fn parallel_parents_require_ghostdag_dev_and_explicit_flag() {
        let mut chain = init_chain_state("testnet-dev".to_string());
        chain.dag.selected_parent_policy = SelectedParentPolicy::GhostdagInspired;
        chain.dag.tips.clear();
        chain.dag.blocks.insert(
            "lower-blue".to_string(),
            tip_block("lower-blue", 10, 10, vec![]),
        );
        chain.dag.blocks.insert(
            "selected-blue".to_string(),
            tip_block("selected-blue", 9, 20, vec![]),
        );
        chain.dag.tips.insert("lower-blue".to_string());
        chain.dag.tips.insert("selected-blue".to_string());

        std::env::set_var("PULSEDAG_EXPERIMENTAL_PARALLEL_PARENTS", "true");
        let legacy = current_template_state(&chain);
        assert_eq!(legacy.parent_hashes, vec!["selected-blue".to_string()]);
        assert!(!legacy.parallel_parents_enabled);

        chain.dag.consensus_mode = pulsedag_core::ConsensusMode::GhostdagDev;
        let ghostdag = current_template_state(&chain);
        std::env::remove_var("PULSEDAG_EXPERIMENTAL_PARALLEL_PARENTS");
        assert!(ghostdag.parallel_parents_enabled);
        assert_eq!(ghostdag.parent_hashes[0], "selected-blue");
        assert!(ghostdag.parent_hashes.contains(&"lower-blue".to_string()));
    }

    #[test]
    fn template_filters_duplicate_transactions_already_in_parallel_parents() {
        let mut chain = init_chain_state("testnet-dev".to_string());
        chain.dag.tips.clear();
        let duplicate = non_coinbase_tx("duplicate-tx", 10);
        let fresh = non_coinbase_tx("fresh-tx", 9);
        chain.dag.blocks.insert(
            "selected-blue".to_string(),
            tip_block("selected-blue", 2, 2, vec![]),
        );
        chain.dag.blocks.insert(
            "parallel".to_string(),
            tip_block(
                "parallel",
                1,
                1,
                vec![
                    pulsedag_core::build_coinbase_transaction("kaspa:qptest", 1, 1),
                    duplicate.clone(),
                ],
            ),
        );
        chain.dag.tips.insert("selected-blue".to_string());
        chain.dag.tips.insert("parallel".to_string());
        chain.dag.consensus_mode = pulsedag_core::ConsensusMode::GhostdagDev;
        std::env::set_var("PULSEDAG_EXPERIMENTAL_PARALLEL_PARENTS", "true");
        chain
            .mempool
            .transactions
            .insert(duplicate.txid.clone(), duplicate);
        chain
            .mempool
            .transactions
            .insert(fresh.txid.clone(), fresh.clone());

        let state = current_template_state(&chain);
        std::env::remove_var("PULSEDAG_EXPERIMENTAL_PARALLEL_PARENTS");
        let (selected, filtered) = template_ordered_transactions(&chain, &state.parent_hashes);

        assert_eq!(filtered, 1);
        assert_eq!(state.duplicate_tx_filtered, 1);
        assert_eq!(
            selected.into_iter().map(|tx| tx.txid).collect::<Vec<_>>(),
            vec![fresh.txid]
        );
    }
    #[test]
    fn task29_work_template_ids_are_compact_and_bind_distinct_work() {
        let chain = init_chain_state("task29-template-work-id".to_string());
        let lifecycle = current_template_state(&chain);
        let first = template_id_for_work(&lifecycle, "block-hash-a");
        let second = template_id_for_work(&lifecycle, "block-hash-b");

        assert_ne!(first, second);
        assert_eq!(first.len(), 72);
        assert!(first.starts_with("v1-work-"));
        assert!(second.starts_with("v1-work-"));
    }

    #[test]
    fn unit_test_template_stores_are_isolated_across_threads() {
        let id = "shared-work-id";
        let record = stored_template_fixture(id, 1, u64::MAX);
        super::store_template(&record);
        assert_eq!(load_template(id).unwrap().height, 1);
        std::thread::spawn(move || {
            assert!(load_template(id).is_none());
            let mut other = record;
            other.height = 2;
            super::store_template(&other);
            assert_eq!(load_template(id).unwrap().height, 2);
        })
        .join()
        .unwrap();
        assert_eq!(load_template(id).unwrap().height, 1);
    }

    #[test]
    fn task29_template_store_retention_is_bounded_and_prunes_expired() {
        let dir = temp_db_path("task29-template-retention");
        let expired = stored_template_fixture("expired", 1, 2);
        store_template_in_dir_at(&dir, &expired, 4, 1, true);

        for index in 0..6u64 {
            let record = stored_template_fixture(&format!("live-{index}"), 100 + index, 1_000);
            store_template_in_dir_at(&dir, &record, 4, 200, true);
        }

        assert!(load_template_from_dir(&dir, "expired").is_none());
        assert!(load_template_from_dir(&dir, "live-0").is_none());
        assert!(load_template_from_dir(&dir, "live-1").is_none());
        for index in 2..6u64 {
            assert!(load_template_from_dir(&dir, &format!("live-{index}")).is_some());
        }
        let json_count = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry.path().extension().and_then(|value| value.to_str()) == Some("json")
            })
            .count();
        assert_eq!(json_count, 4);
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn task29_ghostdag_dev_template_filters_undeclared_sibling_spends() {
        use ed25519_dalek::{Signer, SigningKey};
        use pulsedag_core::{
            accept_transaction_with_result,
            apply::apply_block,
            build_candidate_block, build_coinbase_transaction, dev_mine_header,
            refresh_block_consensus_ids, refresh_block_consensus_ids_with_state,
            retarget::expected_difficulty_for_parent,
            tx::{address_from_public_key, compute_txid, signing_message},
            validation::validate_block,
            AcceptSource, ConsensusMode, TxAcceptanceResult,
        };

        let mut chain = init_chain_state("task29-ghostdag-template-context".into());
        chain.dag.consensus_mode = ConsensusMode::GhostdagDev;
        chain.dag.selected_parent_policy = SelectedParentPolicy::GhostdagInspired;
        // Force one declared parent even if another test toggles the optional
        // parallel-parent environment flag while this test runs.
        chain.dag.merge_set_k = 0;
        let key = SigningKey::from_bytes(&[9; 32]);
        let public_key = hex::encode(key.verifying_key().to_bytes());
        let owner = address_from_public_key(&public_key);
        let miner = |state: &ChainState, parent: &str, address: &str, nonce| {
            let parent = parent.to_string();
            let height = state.dag.blocks[&parent].header.height + 1;
            let difficulty = expected_difficulty_for_parent(state, &parent).unwrap();
            let mut block = build_candidate_block(
                vec![parent],
                height,
                difficulty,
                vec![build_coinbase_transaction(address, 50, nonce)],
            );
            block.header.timestamp = 1_700_000_000 + height;
            refresh_block_consensus_ids_with_state(&mut block, state).unwrap();
            let (header, mined, _, _) = dev_mine_header(block.header.clone(), 1_000_000);
            assert!(mined);
            block.header = header;
            refresh_block_consensus_ids(&mut block);
            block
        };
        let genesis = chain.dag.genesis_hash.clone();
        let declared = miner(&chain, &genesis, &owner, 11);
        let unrelated = miner(&chain, &genesis, &owner, 12);
        apply_block(&declared, &mut chain).unwrap();
        let tip = miner(&chain, &declared.hash, "tip-miner", 13);
        apply_block(&tip, &mut chain).unwrap();
        apply_block(&unrelated, &mut chain).unwrap();
        assert_eq!(
            current_template_state(&chain).parent_hashes,
            vec![tip.hash.clone()]
        );

        let spend = |parent_txid: &str, amount, nonce| {
            let mut tx = Transaction {
                txid: String::new(),
                version: 1,
                inputs: vec![TxInput {
                    previous_output: OutPoint {
                        txid: parent_txid.to_string(),
                        index: 0,
                    },
                    public_key: public_key.clone(),
                    signature: String::new(),
                }],
                outputs: vec![TxOutput {
                    address: owner.clone(),
                    amount,
                }],
                fee: 1,
                nonce,
            };
            tx.inputs[0].signature = hex::encode(key.sign(&signing_message(&tx)).to_bytes());
            tx.txid = compute_txid(&tx);
            tx
        };
        let excluded = spend(&unrelated.transactions[0].txid, 49, 21);
        let excluded_child = spend(&excluded.txid, 48, 22);
        let included = spend(&declared.transactions[0].txid, 49, 23);
        let included_child = spend(&included.txid, 48, 24);
        for (index, tx) in [&excluded, &excluded_child, &included, &included_child]
            .into_iter()
            .enumerate()
        {
            assert_eq!(
                accept_transaction_with_result(tx.clone(), &mut chain, AcceptSource::Rpc),
                TxAcceptanceResult::Accepted
            );
            chain
                .mempool
                .first_seen
                .insert(tx.txid.clone(), index as u64);
        }

        let root_before = chain.utxo.compute_state_root().unwrap();
        let path = temp_db_path("task29-ghostdag-template-context");
        let state = TestState {
            chain: Arc::new(RwLock::new(chain)),
            storage: Arc::new(Storage::open(path.to_str().unwrap()).unwrap()),
            runtime: Arc::new(RwLock::new(NodeRuntimeStats::default())),
            p2p: None,
        };
        let Json(response) = post_mining_template(
            State(state.clone()),
            Json(GetBlockTemplateRequest {
                miner_address: "task29-template-miner".into(),
            }),
        )
        .await;
        let template = response
            .data
            .unwrap_or_else(|| panic!("context-valid template expected: {:?}", response.error));
        let mut block = template.block;
        assert_eq!(block.header.parents, vec![tip.hash.clone()]);
        assert_eq!(
            block.transactions[1..]
                .iter()
                .map(|tx| tx.txid.clone())
                .collect::<Vec<_>>(),
            vec![included.txid.clone(), included_child.txid.clone()]
        );
        let (header, mined, _, _) = dev_mine_header(block.header.clone(), 1_000_000);
        assert!(mined);
        block.header = header;
        refresh_block_consensus_ids(&mut block);

        let chain = state.chain.read().await;
        validate_block(&block, &chain).unwrap();
        assert_eq!(chain.utxo.compute_state_root().unwrap(), root_before);
        assert_eq!(chain.mempool.transactions.len(), 4);
        for tx in [&excluded, &excluded_child, &included, &included_child] {
            assert!(chain.mempool.transactions.contains_key(&tx.txid));
        }

        // If both tips are declared, the excluded funding is in context and
        // the very same transactions should now be eligible, not blacklisted.
        let parents = vec![tip.hash.clone(), unrelated.hash.clone()];
        let (ordered, _) = template_ordered_transactions(&chain, &parents);
        let mut merge = legacy_template_selection_base(
            &parents,
            tip.header.height + 1,
            expected_difficulty_for_parent(&chain, &tip.hash).unwrap(),
            &[build_coinbase_transaction("merge-miner", 50, 25)],
        );
        pulsedag_core::mining::finalize_ghostdag_dev_template(&mut merge, &chain, &ordered)
            .unwrap();
        assert_eq!(
            merge.transactions[1..]
                .iter()
                .map(|tx| tx.txid.clone())
                .collect::<Vec<_>>(),
            vec![
                excluded.txid,
                excluded_child.txid,
                included.txid,
                included_child.txid,
            ]
        );
        drop(chain);
        drop(state);
        let _ = fs::remove_dir_all(path);
    }

    #[tokio::test]
    async fn legacy_template_keeps_the_ordered_prefix_within_the_block_budget() {
        let path = temp_db_path("block-budget-template");
        let mut chain = init_chain_state("block-budget-template".to_string());
        let key = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        let public_key = hex::encode(key.verifying_key().to_bytes());
        let owner = pulsedag_core::tx::address_from_public_key(&public_key);
        for i in 0..3_000u64 {
            let funding = pulsedag_core::types::OutPoint {
                txid: format!("{:064x}", i + 10_000),
                index: 0,
            };
            // Fund the spent outpoint so the template's state root applies.
            chain.utxo.utxos.insert(
                funding.clone(),
                pulsedag_core::types::Utxo {
                    outpoint: funding.clone(),
                    address: owner.clone(),
                    amount: 1_001,
                    coinbase: false,
                    height: 0,
                },
            );
            chain
                .utxo
                .address_index
                .entry(owner.clone())
                .or_default()
                .push(funding.clone());
            let mut tx = Transaction {
                txid: String::new(),
                version: 1,
                inputs: vec![pulsedag_core::types::TxInput {
                    previous_output: funding,
                    public_key: public_key.clone(),
                    signature: String::new(),
                }],
                outputs: vec![pulsedag_core::types::TxOutput {
                    address: "pulse1".to_string() + &"cd".repeat(20),
                    amount: 1_000,
                }],
                fee: 1,
                nonce: i,
            };
            use ed25519_dalek::Signer;
            let signature = key.sign(&pulsedag_core::tx::signing_message(&tx));
            tx.inputs[0].signature = hex::encode(signature.to_bytes());
            tx.txid = pulsedag_core::tx::compute_txid(&tx);
            chain.mempool.first_seen.insert(tx.txid.clone(), i);
            chain.mempool.transactions.insert(tx.txid.clone(), tx);
        }
        let (ordered, _) = template_ordered_transactions(&chain, &[]);
        let state = TestState {
            chain: Arc::new(RwLock::new(chain)),
            storage: Arc::new(Storage::open(path.to_str().unwrap()).unwrap()),
            runtime: Arc::new(RwLock::new(NodeRuntimeStats::default())),
            p2p: None,
        };
        let Json(response) = post_mining_template(
            State(state),
            Json(GetBlockTemplateRequest {
                miner_address: "kaspa:qpbudgetminer".to_string(),
            }),
        )
        .await;
        let template = response
            .data
            .unwrap_or_else(|| panic!("template expected: {:?}", response.error));
        let engine = pulsedag_core::canonical_pow_engine();
        assert_eq!(template.algorithm, engine.algorithm_name());
        assert_eq!(template.pow_engine, engine.engine_name());
        assert_eq!(template.metrics_hint.algorithm, template.algorithm);
        let included = template.block.transactions.len() - 1;
        assert!(included > 0 && included < ordered.len());
        pulsedag_core::block_size::validate_block_size_budget(&template.block)
            .expect("template block within budget");
        // The kept transactions are exactly the dependency-ordered prefix.
        let kept: Vec<_> = template.block.transactions[1..]
            .iter()
            .map(|tx| tx.txid.clone())
            .collect();
        let prefix: Vec<_> = ordered[..included]
            .iter()
            .map(|tx| tx.txid.clone())
            .collect();
        assert_eq!(kept, prefix);
        // Selection sized the base exactly as the finalized block: same
        // header string lengths (64-character state root), hash and coinbase.
        let mut finalized_base = template.block.clone();
        finalized_base.transactions.truncate(1);
        let selection_base = legacy_template_selection_base(
            &template.block.header.parents,
            template.block.header.height,
            template.block.header.difficulty,
            &template.block.transactions[..1],
        );
        assert_eq!(
            pulsedag_core::block_size::block_consensus_size(&finalized_base),
            pulsedag_core::block_size::block_consensus_size(&selection_base)
        );
    }

    #[tokio::test]
    async fn task29_multi_miner_templates_keep_independent_work_records() {
        let path = temp_db_path("task29-multi-miner-template");
        let state = TestState {
            chain: Arc::new(RwLock::new(init_chain_state(
                "task29-multi-miner".to_string(),
            ))),
            storage: Arc::new(Storage::open(path.to_str().unwrap()).unwrap()),
            runtime: Arc::new(RwLock::new(NodeRuntimeStats::default())),
            p2p: None,
        };

        let Json(first_response) = post_mining_template(
            State(state.clone()),
            Json(GetBlockTemplateRequest {
                miner_address: "kaspa:qptask29miner-a".to_string(),
            }),
        )
        .await;
        let first = first_response.data.expect("first template expected");
        let Json(second_response) = post_mining_template(
            State(state.clone()),
            Json(GetBlockTemplateRequest {
                miner_address: "kaspa:qptask29miner-b".to_string(),
            }),
        )
        .await;
        let second = second_response.data.expect("second template expected");

        assert_ne!(first.template_id, second.template_id);
        assert_ne!(
            first.block.header.merkle_root,
            second.block.header.merkle_root
        );
        let first_stored =
            load_template(&first.template_id).expect("first work must remain stored");
        let second_stored =
            load_template(&second.template_id).expect("second work must remain stored");
        assert_eq!(first_stored.miner_address, "kaspa:qptask29miner-a");
        assert_eq!(second_stored.miner_address, "kaspa:qptask29miner-b");
        let runtime = state.runtime.read().await;
        assert_eq!(runtime.external_mining_templates_emitted, 2);
        assert_eq!(runtime.external_mining_templates_invalidated, 0);
        assert_eq!(runtime.external_mining_stale_work_detected, 0);
    }

    #[test]
    fn template_id_changes_when_mempool_changes() {
        let mut chain = init_chain_state("testnet-dev".to_string());
        let state_before = current_template_state(&chain);
        let before = template_id_for_state(&state_before);

        let tx = pulsedag_core::build_coinbase_transaction("kaspa:qptest", 1, 1);
        chain.mempool.transactions.insert(tx.txid.clone(), tx);
        let state_after = current_template_state(&chain);
        let after = template_id_for_state(&state_after);

        assert_ne!(before, after);
        assert_eq!(state_after.mempool_tx_count, 1);
    }

    #[test]
    fn template_ordering_keeps_parent_before_child_even_when_child_fee_is_higher() {
        let mut chain = init_chain_state("testnet-dev".to_string());
        let parent = Transaction {
            txid: "parent".to_string(),
            version: 1,
            inputs: vec![TxInput {
                previous_output: OutPoint {
                    txid: "utxo-parent".to_string(),
                    index: 0,
                },
                public_key: "pk".to_string(),
                signature: "sig".to_string(),
            }],
            outputs: vec![],
            fee: 1,
            nonce: 1,
        };
        let child = Transaction {
            txid: "child".to_string(),
            version: 1,
            inputs: vec![TxInput {
                previous_output: OutPoint {
                    txid: parent.txid.clone(),
                    index: 0,
                },
                public_key: "pk".to_string(),
                signature: "sig".to_string(),
            }],
            outputs: vec![],
            fee: 100,
            nonce: 2,
        };

        chain
            .mempool
            .transactions
            .insert(child.txid.clone(), child.clone());
        chain
            .mempool
            .transactions
            .insert(parent.txid.clone(), parent.clone());

        let (ordered_txs, filtered) = template_ordered_transactions(&chain, &[]);
        let ordered = ordered_txs
            .into_iter()
            .map(|tx| tx.txid)
            .collect::<Vec<_>>();
        assert_eq!(filtered, 0);
        assert_eq!(ordered, vec![parent.txid, child.txid]);
    }

    #[test]
    fn template_freshness_windows_are_coherent() {
        let created = 1_700_000_000;
        let (not_before, expiry, hard_expiry) = template_freshness_window(created, 0);
        assert_eq!(not_before, created);
        assert_eq!(expiry, created + TEMPLATE_TTL_SECS);
        assert_eq!(hard_expiry, expiry + TEMPLATE_FRESHNESS_GRACE_SECS);

        let explicit_expiry = created + 5;
        let (_, expiry_explicit, hard_expiry_explicit) =
            template_freshness_window(created, explicit_expiry);
        assert_eq!(expiry_explicit, explicit_expiry);
        assert_eq!(
            hard_expiry_explicit,
            explicit_expiry + TEMPLATE_FRESHNESS_GRACE_SECS
        );
    }
    #[tokio::test]
    async fn isolated_mining_node_does_not_get_template_when_p2p_zero_peer() {
        let state = test_state_with_status(P2pStatus {
            mode: P2P_MODE_LIBP2P_REAL.to_string(),
            runtime_started: true,
            listening: vec!["/ip4/127.0.0.1/tcp/19080".to_string()],
            bootnodes_configured: vec!["/ip4/127.0.0.1/tcp/19081/p2p/peer-a".to_string()],
            asymmetric_connectivity_diagnostics: vec![
                "bootnode_peer_accounting_mismatch".to_string()
            ],
            ..P2pStatus::default()
        });

        let reason = mining_template_unavailable_reason(&state).await.unwrap();
        assert!(reason.contains("peer_count=0"));
        assert!(reason.contains("bootnode_peer_accounting_mismatch"));
    }
}

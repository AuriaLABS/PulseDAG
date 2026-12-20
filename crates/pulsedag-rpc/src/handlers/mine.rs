use crate::{
    api::{ApiResponse, MineRequest, RpcStateLike},
    handlers::monetary_activation_guard::{
        ensure_legacy_mining_disabled_when_monetary_v3_active, MONETARY_V3_LEGACY_MINING_DISABLED,
    },
};
use axum::{extract::State, Json};
use pulsedag_core::{
    accept_block, consensus_difficulty_snapshot, dev_mine_header, dev_pow_accepts,
    mining::{
        build_candidate_block, build_coinbase_transaction, refresh_block_consensus_ids_with_state,
    },
    AcceptSource,
};

#[derive(Debug, serde::Serialize)]
pub struct MineData {
    pub block_hash: String,
    pub height: u64,
    pub tx_count: usize,
    pub coinbase_amount: u64,
    pub parents: Vec<String>,
    pub pow_hash: String,
    pub pow_target_u64: u64,
    pub pow_accepted_dev: bool,
    pub pow_tries: u64,
    pub final_nonce: u64,
    pub difficulty: u64,
}

#[derive(Debug, serde::Serialize)]
pub struct MinePreviewData {
    pub next_height: u64,
    pub parent_hashes: Vec<String>,
    pub mempool_tx_count: usize,
    pub candidate_tx_count: usize,
    pub coinbase_amount: u64,
    pub miner_address: String,
    pub pow_hash: String,
    pub pow_target_u64: u64,
    pub pow_accepted_dev: bool,
    pub pow_tries: u64,
    pub final_nonce: u64,
    pub difficulty: u64,
}

pub async fn post_mine_preview<S: RpcStateLike>(
    State(state): State<S>,
    Json(req): Json<MineRequest>,
) -> Json<ApiResponse<MinePreviewData>> {
    if let Err(error) =
        ensure_legacy_mining_disabled_when_monetary_v3_active(&state, "/mine/preview")
    {
        return Json(ApiResponse::err(MONETARY_V3_LEGACY_MINING_DISABLED, error));
    }
    let chain_handle = state.chain();
    let chain = chain_handle.read().await;
    if let Some(refusal) = super::monetary_activation_guard::legacy_pow_refusal(&chain) {
        return Json(refusal);
    }
    let parent_hashes = chain.dag.tips.iter().cloned().collect::<Vec<_>>();
    let next_height = chain.dag.best_height + 1;
    let coinbase_amount = 50;
    let mempool_tx_count = chain.mempool.transactions.len();
    let snapshot = consensus_difficulty_snapshot(&chain);
    let header_difficulty = snapshot.expected_bits;
    let difficulty = u64::from(header_difficulty);
    let pow_target_u64 = snapshot.expected_target_u64;
    let mut candidate = build_candidate_block(
        parent_hashes.clone(),
        next_height,
        header_difficulty,
        vec![build_coinbase_transaction(
            &req.miner_address,
            coinbase_amount,
            next_height,
        )],
    );
    if let Err(e) = refresh_block_consensus_ids_with_state(&mut candidate, &chain) {
        return Json(ApiResponse::err("STATE_ROOT_ERROR", e.to_string()));
    }
    let max_tries = req.pow_max_tries.unwrap_or(10_000).min(1_000_000);
    let (mined_header, _accepted, pow_tries, pow_hash) =
        dev_mine_header(candidate.header.clone(), max_tries);
    let pow_accepted_dev = dev_pow_accepts(&mined_header);
    let final_nonce = mined_header.nonce;

    Json(ApiResponse::ok(MinePreviewData {
        next_height,
        parent_hashes,
        mempool_tx_count,
        candidate_tx_count: mempool_tx_count + 1,
        coinbase_amount,
        miner_address: req.miner_address,
        pow_hash,
        pow_target_u64,
        pow_accepted_dev,
        pow_tries,
        final_nonce,
        difficulty,
    }))
}

pub async fn post_mine<S: RpcStateLike>(
    State(state): State<S>,
    Json(req): Json<MineRequest>,
) -> Json<ApiResponse<MineData>> {
    if let Err(error) = ensure_legacy_mining_disabled_when_monetary_v3_active(&state, "/mine") {
        return Json(ApiResponse::err(MONETARY_V3_LEGACY_MINING_DISABLED, error));
    }
    let chain_handle = state.chain();
    let mut chain = chain_handle.write().await;
    if let Some(refusal) = super::monetary_activation_guard::legacy_pow_refusal(&chain) {
        return Json(refusal);
    }
    let parents = chain.dag.tips.iter().cloned().collect::<Vec<_>>();
    let height = chain.dag.best_height + 1;
    let reward = 50;
    let snapshot = consensus_difficulty_snapshot(&chain);
    let header_difficulty = snapshot.expected_bits;
    let difficulty = u64::from(header_difficulty);
    let pow_target_u64 = snapshot.expected_target_u64;
    let mut txs = vec![build_coinbase_transaction(
        &req.miner_address,
        reward,
        height,
    )];
    let mut mempool_txs = chain
        .mempool
        .transactions
        .values()
        .cloned()
        .collect::<Vec<_>>();
    mempool_txs.sort_by(|a, b| a.txid.cmp(&b.txid));
    txs.extend(mempool_txs);
    let mut block = build_candidate_block(parents.clone(), height, header_difficulty, txs);
    if let Err(e) = refresh_block_consensus_ids_with_state(&mut block, &chain) {
        return Json(ApiResponse::err("STATE_ROOT_ERROR", e.to_string()));
    }
    let max_tries = req.pow_max_tries.unwrap_or(10_000).min(1_000_000);
    let (mined_header, _accepted, pow_tries, pow_hash) =
        dev_mine_header(block.header.clone(), max_tries);
    block.header = mined_header;
    match accept_block(block.clone(), &mut chain, AcceptSource::LocalMining) {
        Ok(_) => {
            let snapshot = chain.clone();
            drop(chain);
            if let Err(e) = state
                .storage()
                .persist_block_and_chain_state(&block, &snapshot)
            {
                return Json(ApiResponse::err("STORAGE_ERROR", e.to_string()));
            }
            if let Some(p2p) = state.p2p() {
                let _ = p2p.broadcast_block(&block);
            }
            let pow_accepted_dev = dev_pow_accepts(&block.header);
            let final_nonce = block.header.nonce;
            Json(ApiResponse::ok(MineData {
                block_hash: block.hash,
                height,
                tx_count: block.transactions.len(),
                coinbase_amount: reward,
                parents,
                pow_hash,
                pow_target_u64,
                pow_accepted_dev,
                pow_tries,
                final_nonce,
                difficulty,
            }))
        }
        Err(e) => Json(ApiResponse::err("MINE_ERROR", e.to_string())),
    }
}

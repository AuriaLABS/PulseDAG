use std::collections::BTreeSet;

use crate::{
    apply::apply_transaction,
    errors::PulseError,
    state::ChainState,
    tx::compute_txid,
    types::{
        compute_block_hash, compute_merkle_root, Block, BlockHeader, OutPoint, Transaction,
        TxOutput,
    },
    validation::{
        compute_post_state_root, parent_state_context, validate_created_utxo_outpoints,
        validate_transaction,
    },
};

pub fn current_ts() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

pub fn is_coinbase(tx: &Transaction) -> bool {
    tx.inputs.is_empty() && !tx.outputs.is_empty() && tx.fee == 0
}

pub fn build_coinbase_transaction(miner_address: &str, reward: u64, nonce: u64) -> Transaction {
    let mut tx = Transaction {
        txid: String::new(),
        version: 1,
        inputs: vec![],
        outputs: vec![TxOutput {
            address: miner_address.to_string(),
            amount: reward,
        }],
        fee: 0,
        nonce,
    };
    tx.txid = compute_txid(&tx);
    tx
}

pub fn build_candidate_block(
    parents: Vec<String>,
    height: u64,
    difficulty: u32,
    txs: Vec<Transaction>,
) -> Block {
    let mut block = Block {
        hash: String::new(),
        header: BlockHeader {
            version: 1,
            parents,
            timestamp: current_ts(),
            difficulty,
            nonce: 0,
            merkle_root: compute_merkle_root(&txs),
            state_root: format!("state-{height}"),
            blue_score: height,
            height,
        },
        transactions: txs,
    };
    block.hash = compute_block_hash(&block.header);
    block
}

pub fn refresh_block_consensus_ids(block: &mut Block) {
    block.header.merkle_root = compute_merkle_root(&block.transactions);
    block.hash = compute_block_hash(&block.header);
}

pub fn refresh_block_consensus_ids_with_state(
    block: &mut Block,
    state: &ChainState,
) -> Result<(), PulseError> {
    block.header.merkle_root = compute_merkle_root(&block.transactions);
    block.header.state_root = if state.dag.consensus_mode.ghostdag_metadata_active() {
        let context = parent_state_context(block, state)?;
        // The score is committed by the header hash and PoW, so derive it
        // before mining instead of rewriting it during acceptance.
        block.header.blue_score = crate::ghostdag::classify_merge_set(block, &context).blue_score;
        compute_post_state_root(block, &context)?
    } else {
        compute_post_state_root(block, state)?
    };
    block.hash = compute_block_hash(&block.header);
    Ok(())
}

/// Finalize a coinbase-only GhostdagDev template from dependency-ordered
/// mempool candidates. Selection and commitment use the same declared parent
/// context, not the live UTXO or the mempool's view of unrelated siblings.
/// Unavailable candidates remain in the live mempool and use no block budget.
pub fn finalize_ghostdag_dev_template(
    block: &mut Block,
    state: &ChainState,
    candidates: &[Transaction],
) -> Result<(), PulseError> {
    if !state.dag.consensus_mode.ghostdag_metadata_active()
        || block.transactions.len() != 1
        || !is_coinbase(&block.transactions[0])
    {
        return Err(PulseError::InvalidBlock(
            "expected GhostdagDev coinbase-only template".into(),
        ));
    }
    let context = parent_state_context(block, state)?;
    validate_created_utxo_outpoints(block, &context)?;
    // The budget must include the final root and hash lengths.
    block.header.state_root = "0".repeat(64);
    refresh_block_consensus_ids(block);
    crate::block_size::validate_block_size_budget(block)?;

    let mut working = context.clone();
    let height = block.header.height;
    apply_transaction(&block.transactions[0], &mut working, height)?;
    let mut included_txids = BTreeSet::from([block.transactions[0].txid.clone()]);
    let selected = crate::block_size::select_within_block_budget_if(block, candidates, |tx| {
        if included_txids.contains(&tx.txid)
            || tx.outputs.iter().enumerate().any(|(index, _)| {
                context.utxo.utxos.contains_key(&OutPoint {
                    txid: tx.txid.clone(),
                    index: index as u32,
                })
            })
            || validate_transaction(tx, &working).is_err()
        {
            return false;
        }
        // apply_transaction preflights all inputs and outputs, so errors
        // cannot partially change the working state used by later candidates.
        if apply_transaction(tx, &mut working, height).is_err() {
            return false;
        }
        included_txids.insert(tx.txid.clone());
        true
    });
    block.transactions.extend(selected);
    validate_created_utxo_outpoints(block, &context)?;
    block.header.blue_score = crate::ghostdag::classify_merge_set(block, &context).blue_score;
    // Use the ordinary block commitment computation against the exact
    // context just used for selection. No second ancestry reconstruction.
    block.header.state_root = compute_post_state_root(block, &context)?;
    refresh_block_consensus_ids(block);
    crate::block_size::validate_block_size_budget(block)?;
    Ok(())
}

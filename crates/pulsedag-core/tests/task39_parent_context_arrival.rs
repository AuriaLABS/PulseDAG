//! Task39 diagnostic regression, experimental GhostdagDev only (#1039).
//! An immutable single-parent block must not depend on whether an unrelated
//! sibling reached a validator before it. This is not a native-v3 activation test.

use pulsedag_core::{
    apply::apply_block, build_candidate_block, build_coinbase_transaction, classify_merge_set,
    dev_mine_header, genesis::init_chain_state, preferred_tip_hash, refresh_block_consensus_ids,
    refresh_block_consensus_ids_with_state, retarget::expected_difficulty_for_parent,
    validation::validate_block, Block, ChainState, ConsensusMode, SelectedParentPolicy,
};

const TIMESTAMP: u64 = 1_700_000_000;

fn mine_child(state: &ChainState, parent: &Block, miner: &str, nonce: u64) -> Block {
    let difficulty = expected_difficulty_for_parent(state, &parent.hash).unwrap();
    let mut block = build_candidate_block(
        vec![parent.hash.clone()],
        parent.header.height + 1,
        difficulty,
        vec![build_coinbase_transaction(miner, 50, nonce)],
    );
    block.header.timestamp = TIMESTAMP + block.header.height;
    block.header.blue_score = classify_merge_set(&block, state).blue_score;
    refresh_block_consensus_ids_with_state(&mut block, state).unwrap();
    let (header, mined, _, _) = dev_mine_header(block.header.clone(), 1_000_000);
    assert!(mined, "fixture must have genuine PoW");
    block.header = header;
    refresh_block_consensus_ids(&mut block);
    block
}

#[test]
fn ghostdag_dev_single_parent_block_is_independent_of_unrelated_sibling_arrival() {
    let mut base = init_chain_state("task39-parent-context-arrival".to_string());
    base.dag.consensus_mode = ConsensusMode::GhostdagDev;
    base.dag.selected_parent_policy = SelectedParentPolicy::GhostdagInspired;
    let genesis = base.dag.blocks.get(&base.dag.genesis_hash).unwrap();
    let left = mine_child(&base, genesis, "task39-left", 1);
    let right = mine_child(&base, genesis, "task39-right", 2);

    let mut sibling_first = base.clone();
    apply_block(&left, &mut sibling_first).unwrap();
    apply_block(&right, &mut sibling_first).unwrap();
    assert_eq!(sibling_first.dag.tips.len(), 2);

    // Select the actual preferred tip, irrespective of the tie-break result.
    let preferred = preferred_tip_hash(&sibling_first).unwrap();
    let (declared_parent, unrelated) = if preferred == left.hash {
        (&left, &right)
    } else {
        assert_eq!(preferred, right.hash);
        (&right, &left)
    };

    let mut child_first = base;
    apply_block(declared_parent, &mut child_first).unwrap();
    assert_eq!(preferred_tip_hash(&child_first), Some(preferred.clone()));
    assert_eq!(preferred_tip_hash(&sibling_first), Some(preferred));

    // The miner has the declared parent but not its unrelated sibling.
    let child = mine_child(&child_first, declared_parent, "task39-child", 3);
    validate_block(&child, &child_first).expect("child must validate at its originating node");
    assert_eq!(child.header.parents, vec![declared_parent.hash.clone()]);
    assert!(!child_first.dag.blocks.contains_key(&unrelated.hash));
    assert!(sibling_first.dag.blocks.contains_key(&unrelated.hash));

    // Peer validation must agree on the very same block. In particular, a
    // sibling omitted from its parent list cannot change its state commitment.
    validate_block(&child, &sibling_first)
        .expect("unrelated sibling arrival must not invalidate an identical parent-bound block");

    apply_block(&child, &mut child_first).unwrap();
    apply_block(unrelated, &mut child_first).unwrap();
    apply_block(&child, &mut sibling_first).unwrap();

    // Once both nodes have the same blocks, consensus state must converge.
    assert_eq!(
        child_first.dag.selected_chain,
        sibling_first.dag.selected_chain
    );
    assert_eq!(child_first.dag.ordered_dag, sibling_first.dag.ordered_dag);
    assert_eq!(
        child_first.utxo.compute_state_root().unwrap(),
        sibling_first.utxo.compute_state_root().unwrap()
    );
}

fn mine_candidate(
    state: &ChainState,
    parents: Vec<String>,
    txs: Vec<pulsedag_core::types::Transaction>,
) -> Block {
    let height = parents
        .iter()
        .map(|parent| state.dag.blocks[parent].header.height)
        .max()
        .unwrap()
        + 1;
    let mut block = build_candidate_block(parents, height, 1, txs);
    block.header.timestamp = TIMESTAMP + height;
    let selected_parent = classify_merge_set(&block, state).selected_parent.unwrap();
    block.header.difficulty = expected_difficulty_for_parent(state, &selected_parent).unwrap();
    refresh_block_consensus_ids_with_state(&mut block, state).unwrap();
    let (header, mined, _, _) = dev_mine_header(block.header.clone(), 1_000_000);
    assert!(mined, "fixture must have genuine PoW");
    block.header = header;
    refresh_block_consensus_ids(&mut block);
    block
}

fn signed_spend(
    key: &ed25519_dalek::SigningKey,
    funding: &Block,
    address: &str,
    nonce: u64,
) -> pulsedag_core::types::Transaction {
    use ed25519_dalek::Signer;
    use pulsedag_core::{
        tx::{compute_txid, signing_message},
        types::{OutPoint, Transaction, TxInput, TxOutput},
    };
    let mut tx = Transaction {
        txid: String::new(),
        version: 1,
        inputs: vec![TxInput {
            previous_output: OutPoint {
                txid: funding.transactions[0].txid.clone(),
                index: 0,
            },
            public_key: hex::encode(key.verifying_key().to_bytes()),
            signature: String::new(),
        }],
        outputs: vec![TxOutput {
            address: address.into(),
            amount: 49,
        }],
        fee: 1,
        nonce,
    };
    tx.inputs[0].signature = hex::encode(key.sign(&signing_message(&tx)).to_bytes());
    tx.txid = compute_txid(&tx);
    tx
}

#[test]
fn ghostdag_dev_merge_context_is_parent_bound_and_preserves_conflict_replay() {
    use pulsedag_core::{
        tx::address_from_public_key, types::OutPoint, validation::parent_state_context,
    };

    let mut base = init_chain_state("task39-merge-context".into());
    base.dag.consensus_mode = ConsensusMode::GhostdagDev;
    base.dag.selected_parent_policy = SelectedParentPolicy::GhostdagInspired;
    let key = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let owner = address_from_public_key(&hex::encode(key.verifying_key().to_bytes()));
    let genesis = &base.dag.blocks[&base.dag.genesis_hash];
    let funding = mine_child(&base, genesis, &owner, 11);
    apply_block(&funding, &mut base).unwrap();

    let left = mine_candidate(
        &base,
        vec![funding.hash.clone()],
        vec![
            build_coinbase_transaction("merge-left", 51, 12),
            signed_spend(&key, &funding, "left-winner", 13),
        ],
    );
    let right = mine_candidate(
        &base,
        vec![funding.hash.clone()],
        vec![
            build_coinbase_transaction("merge-right", 51, 14),
            signed_spend(&key, &funding, "right-winner", 15),
        ],
    );
    let unrelated = mine_child(&base, &funding, "undeclared", 16);
    let mut declared_only = base.clone();
    apply_block(&left, &mut declared_only).unwrap();
    apply_block(&right, &mut declared_only).unwrap();
    let mut extra_first = base;
    apply_block(&unrelated, &mut extra_first).unwrap();
    apply_block(&right, &mut extra_first).unwrap();
    apply_block(&left, &mut extra_first).unwrap();

    let parents = vec![left.hash.clone(), right.hash.clone()];
    let txs = vec![build_coinbase_transaction("join", 50, 17)];
    let join = mine_candidate(&declared_only, parents.clone(), txs.clone());
    let rebuilt_join = mine_candidate(&extra_first, parents, txs);
    assert_eq!(join.header.state_root, rebuilt_join.header.state_root);
    assert_eq!(join.header.blue_score, rebuilt_join.header.blue_score);
    validate_block(&join, &extra_first).unwrap();

    let context = parent_state_context(&join, &extra_first).unwrap();
    assert!(context.dag.blocks.contains_key(&left.hash));
    assert!(context.dag.blocks.contains_key(&right.hash));
    assert!(!context.dag.blocks.contains_key(&unrelated.hash));
    let outpoint = |block: &Block, index: usize| OutPoint {
        txid: block.transactions[index].txid.clone(),
        index: 0,
    };
    assert!(context.utxo.utxos.contains_key(&outpoint(&left, 0)));
    assert!(context.utxo.utxos.contains_key(&outpoint(&right, 0)));
    assert!(!context.utxo.utxos.contains_key(&outpoint(&unrelated, 0)));
    assert_ne!(
        context.utxo.utxos.contains_key(&outpoint(&left, 1)),
        context.utxo.utxos.contains_key(&outpoint(&right, 1))
    );
    assert_eq!(context.dag.ordered_dag_conflict_diagnostics.len(), 1);

    apply_block(&join, &mut declared_only).unwrap();
    apply_block(&unrelated, &mut declared_only).unwrap();
    apply_block(&join, &mut extra_first).unwrap();
    assert_eq!(declared_only.dag.ordered_dag, extra_first.dag.ordered_dag);
    assert_eq!(
        declared_only.utxo.compute_state_root().unwrap(),
        extra_first.utxo.compute_state_root().unwrap()
    );
}

#[test]
fn ghostdag_dev_parent_context_rejects_missing_or_corrupt_history() {
    use pulsedag_core::{errors::PulseError, validation::parent_state_context};

    let mut state = init_chain_state("task39-parent-history".into());
    state.dag.consensus_mode = ConsensusMode::GhostdagDev;
    state.dag.selected_parent_policy = SelectedParentPolicy::GhostdagInspired;
    let genesis = &state.dag.blocks[&state.dag.genesis_hash];
    let parent = mine_child(&state, genesis, "parent", 21);
    apply_block(&parent, &mut state).unwrap();
    let child = mine_child(&state, &parent, "child", 22);

    let mut missing = state.clone();
    missing.dag.blocks.remove(&missing.dag.genesis_hash);
    assert!(matches!(
        parent_state_context(&child, &missing),
        Err(PulseError::ParentStateContextUnavailable { .. })
    ));
    let mut candidate = child.clone();
    assert!(matches!(
        refresh_block_consensus_ids_with_state(&mut candidate, &missing),
        Err(PulseError::ParentStateContextUnavailable { .. })
    ));

    let mut corrupt = state;
    corrupt
        .dag
        .blocks
        .get_mut(&parent.hash)
        .unwrap()
        .transactions[0]
        .outputs[0]
        .amount += 1;
    assert!(matches!(
        parent_state_context(&child, &corrupt),
        Err(PulseError::ParentStateContextUnavailable { .. })
    ));
}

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

use std::collections::BTreeSet;

use crate::{
    accept::{
        mutate_chain_state_serialized, AcceptSource, AtomicBlockAcceptance, BlockAcceptanceResult,
    },
    acceptance_v2::commit_ghostdag_v1_metadata_for_activated_v2,
    apply::apply_transaction,
    errors::PulseError,
    ghostdag_v1::classify_merge_set_v1,
    header_v2::{compute_block_hash_v2, validate_block_header_v2_shape},
    mempool_protocol::reconcile_mempool_for_protocol,
    mining::{current_ts, is_coinbase},
    ordering_v2::{derive_ordered_dag_v2, OrderingV2Error},
    pow::dev_max_future_drift_secs,
    pow_protocol::{resolve_pow_validation_path, validate_pow_for_protocol, PowValidationPath},
    protocol::{ProtocolActivationIdentity, BLOCK_HEADER_VERSION_V2},
    retarget::expected_difficulty_for_parent,
    state::ChainState,
    state_replay_v2::materialize_authoritative_state_v2,
    tx::{compute_txid_v2, TRANSACTION_VERSION_V2},
    tx_protocol::validate_transaction_for_protocol,
    types::{compute_merkle_root, Block},
    validation::{validate_coinbase_reward, validate_created_utxo_outpoints},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivatedV2P2pDisposition {
    Finalizable,
    DeferredContext,
    MissingParent,
    Duplicate,
    Rejected(BlockAcceptanceResult),
}

fn invalid_network_block(message: impl Into<String>) -> PulseError {
    PulseError::InvalidBlock(format!(
        "activated-v2 p2p block acceptance: {}",
        message.into()
    ))
}

pub(crate) fn classify_network_block_error(error: &PulseError) -> BlockAcceptanceResult {
    match error {
        PulseError::BlockAlreadyExists => BlockAcceptanceResult::Duplicate,
        PulseError::InvalidBlock(message) => {
            let normalized = message.to_ascii_lowercase();
            if normalized.contains("missing parent") {
                BlockAcceptanceResult::MissingParent
            } else if normalized.contains("state root")
                || normalized.contains("ordered dag")
                || normalized.contains("ordering")
            {
                BlockAcceptanceResult::Rejected(error.to_string())
            } else if normalized.contains("difficulty")
                || normalized.contains("proof of work")
                || normalized.contains("pow")
            {
                BlockAcceptanceResult::InvalidPow
            } else {
                BlockAcceptanceResult::Malformed
            }
        }
        PulseError::InvalidTransaction(_)
        | PulseError::InvalidTxid
        | PulseError::InvalidSignature
        | PulseError::DoubleSpend
        | PulseError::InsufficientFunds
        | PulseError::UtxoNotFound => BlockAcceptanceResult::InvalidTransaction,
        PulseError::MissingCoinbase
        | PulseError::MultipleCoinbase
        | PulseError::CoinbaseNotFirst
        | PulseError::ExcessiveCoinbaseReward
        | PulseError::DuplicateUtxoOutpoint(_)
        | PulseError::DuplicateOutpoint(_)
        | PulseError::RewardOverflow => BlockAcceptanceResult::Malformed,
        _ => BlockAcceptanceResult::Rejected(error.to_string()),
    }
}

fn preflight_disposition_from_error(error: &PulseError) -> ActivatedV2P2pDisposition {
    match classify_network_block_error(error) {
        BlockAcceptanceResult::Duplicate => ActivatedV2P2pDisposition::Duplicate,
        BlockAcceptanceResult::MissingParent => ActivatedV2P2pDisposition::MissingParent,
        result => ActivatedV2P2pDisposition::Rejected(result),
    }
}

fn validate_network_block_staging_envelope(
    block: &Block,
    state: &ChainState,
    identity: &ProtocolActivationIdentity,
) -> Result<(), PulseError> {
    if resolve_pow_validation_path(identity, state)? != PowValidationPath::ActivatedV2 {
        return Err(invalid_network_block(
            "requires the activated_v2 protocol identity",
        ));
    }
    crate::block_size::validate_block_size_budget_for_protocol(block, identity)?;
    if state.dag.blocks.contains_key(&block.hash) {
        return Err(PulseError::BlockAlreadyExists);
    }
    if block.header.version != BLOCK_HEADER_VERSION_V2 {
        return Err(invalid_network_block(format!(
            "requires block header version {BLOCK_HEADER_VERSION_V2}, got {}",
            block.header.version
        )));
    }
    validate_block_header_v2_shape(&block.header, &identity.chain_id)?;
    if block.header.parents.is_empty() {
        return Err(invalid_network_block(
            "non-genesis network block must contain at least one parent",
        ));
    }
    let computed_hash = compute_block_hash_v2(&block.header, &identity.chain_id)?;
    if computed_hash != block.hash {
        return Err(invalid_network_block(format!(
            "block hash mismatch: supplied {}, computed {}",
            block.hash, computed_hash
        )));
    }

    let mut expected_height = 0_u64;
    let mut newest_parent_timestamp = 0_u64;
    for parent in &block.header.parents {
        let parent_block = state
            .dag
            .blocks
            .get(parent)
            .ok_or_else(|| invalid_network_block(format!("missing parent {parent}")))?;
        expected_height = expected_height.max(parent_block.header.height.saturating_add(1));
        newest_parent_timestamp = newest_parent_timestamp.max(parent_block.header.timestamp);
    }
    if block.header.height != expected_height {
        return Err(invalid_network_block(format!(
            "height {} does not match derived {}",
            block.header.height, expected_height
        )));
    }
    if block.header.timestamp == 0 || block.header.timestamp < newest_parent_timestamp {
        return Err(invalid_network_block(format!(
            "timestamp {} is older than newest parent {}",
            block.header.timestamp, newest_parent_timestamp
        )));
    }
    let max_future = dev_max_future_drift_secs();
    let now = current_ts();
    if block.header.timestamp > now.saturating_add(max_future) {
        return Err(invalid_network_block(format!(
            "timestamp too far in the future: {} > {} + {}",
            block.header.timestamp, now, max_future
        )));
    }

    let classification = classify_merge_set_v1(block, state).map_err(|error| {
        invalid_network_block(format!("ghostdag_v1 classification failed: {error:?}"))
    })?;
    if block.header.blue_score != classification.blue_score {
        return Err(invalid_network_block(format!(
            "blue score {} does not match derived {}",
            block.header.blue_score, classification.blue_score
        )));
    }
    let selected_parent = classification.selected_parent.ok_or_else(|| {
        invalid_network_block("ghostdag_v1 classification produced no selected parent")
    })?;
    let expected_difficulty =
        expected_difficulty_for_parent(state, &selected_parent).ok_or_else(|| {
            invalid_network_block(format!(
                "difficulty context unavailable for selected parent {selected_parent}"
            ))
        })?;
    if block.header.difficulty != expected_difficulty {
        return Err(invalid_network_block(format!(
            "difficulty {} does not match selected-parent derived {}",
            block.header.difficulty, expected_difficulty
        )));
    }

    let Some(coinbase) = block.transactions.first() else {
        return Err(PulseError::MissingCoinbase);
    };
    if !is_coinbase(coinbase) {
        return Err(PulseError::CoinbaseNotFirst);
    }
    if block.transactions.iter().skip(1).any(is_coinbase) {
        return Err(PulseError::MultipleCoinbase);
    }

    let mut seen_txids = BTreeSet::new();
    for transaction in &block.transactions {
        if !seen_txids.insert(transaction.txid.clone()) {
            return Err(invalid_network_block(
                "block contains a duplicate transaction",
            ));
        }
        if transaction.version != TRANSACTION_VERSION_V2 {
            return Err(PulseError::InvalidTransaction(format!(
                "network block transaction {} uses version {}, expected {}",
                transaction.txid, transaction.version, TRANSACTION_VERSION_V2
            )));
        }
        if compute_txid_v2(transaction, &identity.chain_id)? != transaction.txid {
            return Err(PulseError::InvalidTxid);
        }

        if !is_coinbase(transaction) {
            if transaction.outputs.is_empty() {
                return Err(PulseError::InvalidTransaction("no outputs".into()));
            }
            if transaction.inputs.is_empty() {
                return Err(PulseError::InvalidTransaction("no inputs".into()));
            }
            if transaction.outputs.iter().any(|output| output.amount == 0) {
                return Err(PulseError::InvalidTransaction("zero-value output".into()));
            }
            let mut seen_inputs = BTreeSet::new();
            for input in &transaction.inputs {
                if !seen_inputs.insert(input.previous_output.clone()) {
                    return Err(PulseError::InvalidTransaction("duplicate input".into()));
                }
            }
        }
    }
    if compute_merkle_root(&block.transactions) != block.header.merkle_root {
        return Err(invalid_network_block("merkle root mismatch"));
    }
    validate_coinbase_reward(block)?;
    validate_pow_for_protocol(&block.header, state, identity)?;
    Ok(())
}

fn validate_finalizable_network_block_transactions(
    block: &Block,
    state: &ChainState,
    identity: &ProtocolActivationIdentity,
) -> Result<(), PulseError> {
    validate_created_utxo_outpoints(block, state)?;

    let coinbase = block
        .transactions
        .first()
        .ok_or(PulseError::MissingCoinbase)?;

    // Validate spends against the authoritative pre-block UTXO without live
    // mempool spent markers. This is intentionally performed only after the
    // candidate is known to be finalizable in the current authoritative order.
    // Deferred side tips need their own past-subDAG context and must not be
    // rejected against a competing live UTXO projection.
    let mut transaction_context = state.clone();
    transaction_context.mempool.transactions.clear();
    transaction_context.mempool.spent_outpoints.clear();
    apply_transaction(coinbase, &mut transaction_context, block.header.height)?;
    for transaction in block.transactions.iter().skip(1) {
        validate_transaction_for_protocol(transaction, &transaction_context, identity)?;
        apply_transaction(transaction, &mut transaction_context, block.header.height)?;
    }
    Ok(())
}

pub(crate) fn validate_network_block_envelope(
    block: &Block,
    state: &ChainState,
    identity: &ProtocolActivationIdentity,
) -> Result<(), PulseError> {
    validate_network_block_staging_envelope(block, state, identity)?;
    validate_finalizable_network_block_transactions(block, state, identity)
}

/// Classify an activated-v2 P2P candidate before the live daemon decides
/// whether to finalize it immediately, stage it as transient DAG context, or
/// send it through missing-parent recovery.
///
/// The preflight validates only branch-independent transaction structure before
/// determining finalizability. It deliberately defers UTXO/outpoint/signature
/// economics for an unabsorbed side tip because validating those against the
/// receiver's competing live branch can reject a block that is valid in its own
/// past-subDAG context.
pub(crate) fn preflight_activated_v2_p2p_block_context(
    block: &Block,
    state: &ChainState,
    identity: &ProtocolActivationIdentity,
) -> ActivatedV2P2pDisposition {
    if let Err(error) = validate_network_block_staging_envelope(block, state, identity) {
        return preflight_disposition_from_error(&error);
    }

    let mut working = state.clone();
    if let Err(error) = commit_ghostdag_v1_metadata_for_activated_v2(block, &mut working, identity)
    {
        return preflight_disposition_from_error(&error);
    }

    let ordered = match derive_ordered_dag_v2(&working) {
        Ok(ordered) => ordered,
        Err(OrderingV2Error::UnclassifiedBlock { .. }) => {
            return ActivatedV2P2pDisposition::DeferredContext;
        }
        Err(error) => {
            return ActivatedV2P2pDisposition::Rejected(BlockAcceptanceResult::Rejected(format!(
                "activated-v2 p2p preflight ordering failed: {error:?}"
            )));
        }
    };

    if ordered.blocks.last() != Some(&block.hash) {
        return ActivatedV2P2pDisposition::DeferredContext;
    }

    ActivatedV2P2pDisposition::Finalizable
}

pub fn preflight_activated_v2_p2p_block(
    block: &Block,
    state: &ChainState,
    identity: &ProtocolActivationIdentity,
) -> ActivatedV2P2pDisposition {
    match preflight_activated_v2_p2p_block_context(block, state, identity) {
        ActivatedV2P2pDisposition::Finalizable => {
            match prepare_activated_v2_p2p_block_state(block, state, identity) {
                Ok(_) => ActivatedV2P2pDisposition::Finalizable,
                Err(error) => preflight_disposition_from_error(&error),
            }
        }
        disposition => disposition,
    }
}

/// Prepare a finalizable activated-v2 block received from the network.
///
/// Unlike the mining-only boundary, this does not require the block parent set
/// to equal the node's current mining-template parent set. It validates the
/// submitted parent set directly through GHOSTDAG-v1 classification, selected-
/// parent difficulty, chain-bound transaction/header identity and v2 PoW.
///
/// This first network slice deliberately accepts only candidates that can be
/// materialized immediately as the authoritative ordered-DAG tip. A valid but
/// still-unabsorbed side tip must be staged by the later live P2P transient-
/// context layer rather than being mislabeled as final canonical state.
pub(crate) fn prepare_activated_v2_p2p_block_state_with_materializer<FMaterialize>(
    block: &Block,
    state: &ChainState,
    identity: &ProtocolActivationIdentity,
    materialize: &FMaterialize,
) -> Result<ChainState, PulseError>
where
    FMaterialize: Fn(&ChainState) -> Result<ChainState, PulseError>,
{
    validate_network_block_envelope(block, state, identity)?;

    let mut working = state.clone();
    commit_ghostdag_v1_metadata_for_activated_v2(block, &mut working, identity)?;
    let mut materialized = materialize(&working).map_err(|error| {
        invalid_network_block(format!(
            "candidate is not yet finalizable in authoritative ordered DAG: {error}"
        ))
    })?;

    let observed_state_root = materialized.utxo.compute_state_root()?;
    if observed_state_root != block.header.state_root {
        return Err(invalid_network_block(format!(
            "state root mismatch for {}: committed {}, authoritative replay produced {}",
            block.hash, block.header.state_root, observed_state_root
        )));
    }
    if materialized.dag.ordered_dag_tip.as_ref() != Some(&block.hash) {
        return Err(invalid_network_block(format!(
            "candidate {} is not the authoritative ordered DAG tip {:?}",
            block.hash, materialized.dag.ordered_dag_tip
        )));
    }

    for transaction in block.transactions.iter().skip(1) {
        if materialized
            .mempool
            .transactions
            .remove(&transaction.txid)
            .is_some()
        {
            materialized.mempool.first_seen.remove(&transaction.txid);
            materialized
                .mempool
                .admission_height
                .remove(&transaction.txid);
            materialized.mempool.counters.confirmed_removed_total = materialized
                .mempool
                .counters
                .confirmed_removed_total
                .saturating_add(1);
        }
        for input in &transaction.inputs {
            materialized
                .mempool
                .spent_outpoints
                .remove(&input.previous_output);
        }
    }
    reconcile_mempool_for_protocol(&mut materialized, identity)?;
    Ok(materialized)
}

pub fn prepare_activated_v2_p2p_block_state(
    block: &Block,
    state: &ChainState,
    identity: &ProtocolActivationIdentity,
) -> Result<ChainState, PulseError> {
    prepare_activated_v2_p2p_block_state_with_materializer(
        block,
        state,
        identity,
        &materialize_authoritative_state_v2,
    )
}

pub(crate) fn accept_activated_v2_p2p_block_atomically_with_materializer<
    FPersist,
    FBroadcast,
    FMaterialize,
>(
    block: Block,
    state: &mut ChainState,
    source: AcceptSource,
    identity: &ProtocolActivationIdentity,
    materialize: &FMaterialize,
    mut persist: FPersist,
    broadcast: FBroadcast,
) -> Result<AtomicBlockAcceptance, PulseError>
where
    FPersist: FnMut(&Block, &ChainState) -> Result<(), PulseError>,
    FBroadcast: FnOnce(&Block) -> Result<(), PulseError>,
    FMaterialize: Fn(&ChainState) -> Result<ChainState, PulseError>,
{
    if !matches!(source, AcceptSource::P2p) {
        return Err(invalid_network_block(
            "network acceptance requires the P2P source boundary",
        ));
    }

    if let Err(error) =
        prepare_activated_v2_p2p_block_state_with_materializer(&block, state, identity, materialize)
    {
        return Ok(AtomicBlockAcceptance::rejected(
            classify_network_block_error(&error),
        ));
    }

    let mutation = match mutate_chain_state_serialized(
        state,
        source.as_str(),
        |base| {
            let prepared = prepare_activated_v2_p2p_block_state_with_materializer(
                &block,
                base,
                identity,
                materialize,
            )?;
            Ok((prepared, ()))
        },
        |prepared| persist(&block, prepared),
    ) {
        Ok(mutation) => mutation,
        Err(error @ PulseError::StorageError(_)) => return Err(error),
        Err(error) => {
            return Ok(AtomicBlockAcceptance::rejected(
                classify_network_block_error(&error),
            ))
        }
    };
    debug_assert_eq!(state.chain_state_generation, mutation.generation);

    broadcast(&block)?;
    Ok(AtomicBlockAcceptance {
        result: BlockAcceptanceResult::Accepted,
        persisted: true,
        committed: true,
        broadcast: true,
    })
}

/// Atomically persist, publish and rebroadcast a finalizable activated-v2 P2P
/// block under one explicit protocol identity.
pub fn accept_activated_v2_p2p_block_atomically<FPersist, FBroadcast>(
    block: Block,
    state: &mut ChainState,
    source: AcceptSource,
    identity: &ProtocolActivationIdentity,
    persist: FPersist,
    broadcast: FBroadcast,
) -> Result<AtomicBlockAcceptance, PulseError>
where
    FPersist: FnMut(&Block, &ChainState) -> Result<(), PulseError>,
    FBroadcast: FnOnce(&Block) -> Result<(), PulseError>,
{
    accept_activated_v2_p2p_block_atomically_with_materializer(
        block,
        state,
        source,
        identity,
        &materialize_authoritative_state_v2,
        persist,
        broadcast,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        build_activated_v2_mining_template, genesis::init_chain_state,
        mining_template_v2::ActivatedV2MiningTemplateSpec,
        ordering_v2::GHOSTDAG_V1_ORDERING_VERSION,
    };

    const CHAIN_ID: &str = "task28-p2p-v2-finalizable";

    fn identity(state: &ChainState) -> ProtocolActivationIdentity {
        ProtocolActivationIdentity::activated_v2(
            state.chain_id.clone(),
            state.dag.genesis_hash.clone(),
            GHOSTDAG_V1_ORDERING_VERSION,
        )
    }

    fn mined_block_with_nonce(
        state: &ChainState,
        identity: &ProtocolActivationIdentity,
        coinbase_nonce: u64,
        miner_address: &str,
    ) -> Block {
        let template = build_activated_v2_mining_template(
            state,
            identity,
            ActivatedV2MiningTemplateSpec {
                miner_address: miner_address.to_string(),
                timestamp: current_ts(),
                coinbase_nonce,
                transactions: Vec::new(),
            },
        )
        .unwrap();
        let mut block = template.block;
        for nonce in 0..=200_000_u64 {
            block.header.nonce = nonce;
            block.hash = compute_block_hash_v2(&block.header, &identity.chain_id).unwrap();
            if validate_pow_for_protocol(&block.header, state, identity).is_ok() {
                return block;
            }
        }
        panic!("expected the PoW-limit fixture to find a valid nonce");
    }

    fn mined_block(state: &ChainState, identity: &ProtocolActivationIdentity) -> Block {
        mined_block_with_nonce(state, identity, 19, "pulse1task28p2p")
    }

    #[test]
    fn preflight_marks_immediately_orderable_candidate_finalizable() {
        let state = init_chain_state(CHAIN_ID.to_string());
        let expected_identity = identity(&state);
        let block = mined_block(&state, &expected_identity);

        assert_eq!(
            preflight_activated_v2_p2p_block(&block, &state, &expected_identity),
            ActivatedV2P2pDisposition::Finalizable
        );
    }

    #[test]
    fn preflight_defers_unabsorbed_side_tip_before_live_branch_utxo_validation() {
        let mut state = init_chain_state(CHAIN_ID.to_string());
        let expected_identity = identity(&state);

        let main_one = mined_block_with_nonce(&state, &expected_identity, 20, "pulse1mainone");
        state =
            prepare_activated_v2_p2p_block_state(&main_one, &state, &expected_identity).unwrap();
        let main_two = mined_block_with_nonce(&state, &expected_identity, 21, "pulse1maintwo");
        state =
            prepare_activated_v2_p2p_block_state(&main_two, &state, &expected_identity).unwrap();

        let fork_state = init_chain_state(CHAIN_ID.to_string());
        let side = mined_block_with_nonce(&fork_state, &expected_identity, 99, "pulse1sidetip");

        assert_eq!(
            preflight_activated_v2_p2p_block(&side, &state, &expected_identity),
            ActivatedV2P2pDisposition::DeferredContext
        );
        assert!(
            prepare_activated_v2_p2p_block_state(&side, &state, &expected_identity).is_err(),
            "the finalizable-only path must still fail closed for an unabsorbed side tip"
        );
    }

    #[test]
    fn preflight_defers_parallel_candidate_when_existing_sibling_becomes_unclassified() {
        let base = init_chain_state(CHAIN_ID.to_string());
        let expected_identity = identity(&base);
        let first = mined_block_with_nonce(&base, &expected_identity, 101, "pulse1siblingone");
        let second = mined_block_with_nonce(&base, &expected_identity, 102, "pulse1siblingtwo");
        assert_ne!(first.hash, second.hash);

        // Selection ties on work/score/height choose the lowest canonical hash.
        // Keep the higher-hash sibling live so adding the lower-hash candidate
        // makes the existing sibling, rather than the candidate, unclassified.
        let (existing, candidate) = if first.hash > second.hash {
            (first, second)
        } else {
            (second, first)
        };
        let live =
            prepare_activated_v2_p2p_block_state(&existing, &base, &expected_identity).unwrap();

        assert_eq!(
            preflight_activated_v2_p2p_block(&candidate, &live, &expected_identity),
            ActivatedV2P2pDisposition::DeferredContext
        );
    }

    #[test]
    fn preflight_preserves_missing_parent_and_duplicate_boundaries() {
        let mut state = init_chain_state(CHAIN_ID.to_string());
        let expected_identity = identity(&state);
        let mut missing = mined_block(&state, &expected_identity);
        missing.header.parents = vec!["missing-parent".to_string()];
        missing.hash = compute_block_hash_v2(&missing.header, &expected_identity.chain_id).unwrap();

        assert_eq!(
            preflight_activated_v2_p2p_block(&missing, &state, &expected_identity),
            ActivatedV2P2pDisposition::MissingParent
        );

        let accepted = mined_block_with_nonce(&state, &expected_identity, 33, "pulse1duplicate");
        state =
            prepare_activated_v2_p2p_block_state(&accepted, &state, &expected_identity).unwrap();
        assert_eq!(
            preflight_activated_v2_p2p_block(&accepted, &state, &expected_identity),
            ActivatedV2P2pDisposition::Duplicate
        );
    }

    #[test]
    fn preflight_wrong_protocol_identity_fails_closed() {
        let state = init_chain_state(CHAIN_ID.to_string());
        let expected_identity = identity(&state);
        let block = mined_block(&state, &expected_identity);
        let legacy = ProtocolActivationIdentity::legacy_from_state(&state);

        assert!(matches!(
            preflight_activated_v2_p2p_block(&block, &state, &legacy),
            ActivatedV2P2pDisposition::Rejected(_)
        ));
    }

    #[test]
    fn valid_v2_block_commits_through_p2p_boundary() {
        let mut state = init_chain_state(CHAIN_ID.to_string());
        let expected_identity = identity(&state);
        let block = mined_block(&state, &expected_identity);
        let block_hash = block.hash.clone();
        let mut persisted = false;
        let mut broadcast = false;

        let accepted = accept_activated_v2_p2p_block_atomically(
            block,
            &mut state,
            AcceptSource::P2p,
            &expected_identity,
            |candidate, prepared| {
                assert_eq!(candidate.hash, block_hash);
                assert!(prepared.dag.blocks.contains_key(&block_hash));
                persisted = true;
                Ok(())
            },
            |candidate| {
                assert_eq!(candidate.hash, block_hash);
                broadcast = true;
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(accepted.result, BlockAcceptanceResult::Accepted);
        assert!(accepted.persisted && accepted.committed && accepted.broadcast);
        assert!(persisted && broadcast);
        assert!(state.dag.blocks.contains_key(&block_hash));
        assert_eq!(
            state.dag.ordered_dag_tip.as_deref(),
            Some(block_hash.as_str())
        );
    }

    #[test]
    fn non_p2p_source_cannot_enter_network_boundary() {
        let mut state = init_chain_state(CHAIN_ID.to_string());
        let expected_identity = identity(&state);
        let block = mined_block(&state, &expected_identity);
        let before = bincode::serialize(&state).unwrap();

        let error = accept_activated_v2_p2p_block_atomically(
            block,
            &mut state,
            AcceptSource::LocalMining,
            &expected_identity,
            |_, _| Ok(()),
            |_| Ok(()),
        )
        .unwrap_err();

        assert!(error.to_string().contains("P2P source boundary"));
        assert_eq!(bincode::serialize(&state).unwrap(), before);
    }

    #[test]
    fn legacy_identity_fails_closed_without_state_mutation() {
        let mut state = init_chain_state(CHAIN_ID.to_string());
        let expected_identity = identity(&state);
        let block = mined_block(&state, &expected_identity);
        let legacy = ProtocolActivationIdentity::legacy_from_state(&state);
        let before = bincode::serialize(&state).unwrap();
        let mut persisted = false;

        let result = accept_activated_v2_p2p_block_atomically(
            block,
            &mut state,
            AcceptSource::P2p,
            &legacy,
            |_, _| {
                persisted = true;
                Ok(())
            },
            |_| Ok(()),
        )
        .unwrap();

        assert!(!result.result.is_accepted());
        assert!(!persisted);
        assert_eq!(bincode::serialize(&state).unwrap(), before);
    }

    #[test]
    fn missing_parent_has_stable_p2p_classification() {
        let mut state = init_chain_state(CHAIN_ID.to_string());
        let expected_identity = identity(&state);
        let mut block = mined_block(&state, &expected_identity);
        block.header.parents = vec!["missing-parent".to_string()];
        block.hash = compute_block_hash_v2(&block.header, &expected_identity.chain_id).unwrap();
        let before = bincode::serialize(&state).unwrap();

        let result = accept_activated_v2_p2p_block_atomically(
            block,
            &mut state,
            AcceptSource::P2p,
            &expected_identity,
            |_, _| Ok(()),
            |_| Ok(()),
        )
        .unwrap();

        assert_eq!(result.result, BlockAcceptanceResult::MissingParent);
        assert!(!result.persisted && !result.committed && !result.broadcast);
        assert_eq!(bincode::serialize(&state).unwrap(), before);
    }
}

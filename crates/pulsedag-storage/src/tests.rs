
    use super::{
        Storage, ACCEPTED_STORAGE_MEMORY_MISMATCH_TOTAL, BLOCK_COMMIT_BATCH_FAILED_TOTAL,
        CHAIN_STATE_KEY, SNAPSHOT_CAPTURED_AT_UNIX_KEY, SNAPSHOT_VERIFICATION_STABLE_FAILURE_TOTAL,
        STARTUP_STORAGE_RECONCILIATION_TOTAL, STORAGE_SCHEMA_VERSION, STORAGE_SCHEMA_VERSION_KEY,
    };
    use std::{
        collections::{BTreeSet, HashMap, HashSet},
        sync::atomic::Ordering,
    };

    use proptest::prelude::*;
    use pulsedag_core::{
        accept::{accept_block, AcceptSource},
        build_candidate_block as raw_build_candidate_block, build_coinbase_transaction,
        compact_snapshot_to_retained_blocks, dev_mine_header,
        errors::PulseError,
        genesis::init_chain_state,
        refresh_block_consensus_ids as raw_refresh_block_consensus_ids,
        refresh_block_consensus_ids_with_state as raw_refresh_block_consensus_ids_with_state,
        state::{ContractRuntimeState, Mempool, UtxoState},
        types::{Block, Hash},
    };

    fn best_tip_hash(state: &pulsedag_core::ChainState) -> String {
        state
            .dag
            .tips
            .iter()
            .min()
            .cloned()
            .unwrap_or_else(|| state.dag.genesis_hash.clone())
    }

    fn build_candidate_block(
        parents: Vec<Hash>,
        height: u64,
        difficulty: u32,
        transactions: Vec<pulsedag_core::types::Transaction>,
    ) -> Block {
        let difficulty = if difficulty == 1 {
            pulsedag_core::retarget::CONSENSUS_POW_LIMIT_BITS
        } else {
            difficulty
        };
        raw_build_candidate_block(parents, height, difficulty, transactions)
    }

    fn mine_current_header(block: &mut Block) {
        let (header, mined, _, _) = dev_mine_header(block.header.clone(), 200_000);
        assert!(mined, "expected storage fixture to satisfy consensus PoW");
        block.header = header;
        raw_refresh_block_consensus_ids(block);
    }

    fn refresh_block_consensus_ids(block: &mut Block) {
        raw_refresh_block_consensus_ids(block);
        mine_current_header(block);
    }

    fn refresh_block_consensus_ids_with_state(
        block: &mut Block,
        state: &pulsedag_core::ChainState,
    ) -> Result<(), PulseError> {
        raw_refresh_block_consensus_ids_with_state(block, state)?;
        mine_current_header(block);
        Ok(())
    }

    fn temp_db_path(test_name: &str) -> String {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir()
            .join(format!("pulsedag-storage-{}-{}", test_name, unique))
            .to_string_lossy()
            .into_owned()
    }

    fn write_schema_version(storage: &Storage, value: &[u8]) {
        let meta_cf = storage.db.cf_handle("meta").expect("meta cf");
        storage
            .db
            .put_cf(&meta_cf, STORAGE_SCHEMA_VERSION_KEY, value)
            .expect("write schema metadata");
    }

    #[test]
    fn storage_schema_metadata_missing_is_initialized_on_open() {
        let path = temp_db_path("schema-missing");
        let storage = Storage::open(&path).expect("open storage with missing schema metadata");
        let metadata = storage
            .storage_schema_metadata()
            .expect("read schema metadata");

        assert_eq!(metadata.schema_version, STORAGE_SCHEMA_VERSION);
        assert!(metadata.compatible);

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn storage_schema_metadata_valid_is_accepted() {
        let path = temp_db_path("schema-valid");
        {
            let storage = Storage::open(&path).expect("open storage");
            write_schema_version(&storage, STORAGE_SCHEMA_VERSION.to_string().as_bytes());
        }

        let reopened = Storage::open(&path).expect("valid schema metadata must open");
        let metadata = reopened
            .storage_schema_metadata()
            .expect("read schema metadata");
        assert_eq!(metadata.schema_version, STORAGE_SCHEMA_VERSION);
        assert!(metadata.compatible);

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn storage_schema_metadata_future_version_is_rejected() {
        let path = temp_db_path("schema-future");
        {
            let storage = Storage::open(&path).expect("open storage");
            write_schema_version(
                &storage,
                (STORAGE_SCHEMA_VERSION + 1).to_string().as_bytes(),
            );
        }

        let err = Storage::open(&path)
            .err()
            .expect("future schema must be rejected");
        let message = err.to_string();
        assert!(
            message.contains("unsupported future storage schema version"),
            "unexpected error: {message}"
        );
        assert!(
            message.contains("newer PulseDAG binary") || message.contains("compatible snapshot"),
            "error should guide operators: {message}"
        );

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn storage_schema_metadata_corrupt_version_is_rejected() {
        let path = temp_db_path("schema-corrupt");
        {
            let storage = Storage::open(&path).expect("open storage");
            write_schema_version(&storage, b"not-a-version");
        }

        let err = Storage::open(&path)
            .err()
            .expect("corrupt schema must be rejected");
        let message = err.to_string();
        assert!(
            message.contains("schema version metadata is corrupt"),
            "unexpected error: {message}"
        );

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn list_blocks_orders_equal_height_by_timestamp_then_hash() {
        let path = temp_db_path("list-equal-height-order");
        let storage = Storage::open(&path).expect("open storage");
        let state = init_chain_state("testnet".to_string());
        let parent = best_tip_hash(&state);
        let mut later_low_hash = build_candidate_block(
            vec![parent.clone()],
            1,
            1,
            vec![build_coinbase_transaction("miner-later-low", 50, 101)],
        );
        later_low_hash.header.timestamp = 50;
        later_low_hash.hash = "000-later-low".to_string();
        let mut earlier_high_hash = build_candidate_block(
            vec![parent.clone()],
            1,
            1,
            vec![build_coinbase_transaction("miner-earlier", 50, 102)],
        );
        earlier_high_hash.header.timestamp = 40;
        earlier_high_hash.hash = "999-earlier-high".to_string();
        let mut same_time_low_hash = build_candidate_block(
            vec![parent],
            1,
            1,
            vec![build_coinbase_transaction("miner-same-low", 50, 103)],
        );
        same_time_low_hash.header.timestamp = 50;
        same_time_low_hash.hash = "001-same-time-low".to_string();

        storage
            .persist_block(&later_low_hash)
            .expect("persist later low hash first");
        storage
            .persist_block(&same_time_low_hash)
            .expect("persist same timestamp second");
        storage
            .persist_block(&earlier_high_hash)
            .expect("persist earlier high hash last");

        let ordered = storage.list_blocks().expect("list blocks");
        let ordered_hashes = ordered.iter().map(|b| b.hash.as_str()).collect::<Vec<_>>();
        assert_eq!(
            ordered_hashes,
            vec!["999-earlier-high", "000-later-low", "001-same-time-low"]
        );

        let _ = std::fs::remove_dir_all(path);
    }

    #[derive(serde::Serialize)]
    struct LegacyDagState {
        blocks: HashMap<Hash, Block>,
        tips: HashSet<Hash>,
        children: HashMap<Hash, Vec<Hash>>,
        genesis_hash: Hash,
        best_height: u64,
    }

    #[derive(serde::Serialize)]
    struct LegacyChainState {
        chain_id: String,
        dag: LegacyDagState,
        utxo: UtxoState,
        mempool: Mempool,
        contracts: ContractRuntimeState,
    }

    fn legacy_chain_state_bytes(state: &pulsedag_core::ChainState) -> Vec<u8> {
        let legacy = LegacyChainState {
            chain_id: state.chain_id.clone(),
            dag: LegacyDagState {
                blocks: state.dag.blocks.clone(),
                tips: state.dag.tips.clone(),
                children: state.dag.children.clone(),
                genesis_hash: state.dag.genesis_hash.clone(),
                best_height: state.dag.best_height,
            },
            utxo: state.utxo.clone(),
            mempool: state.mempool.clone(),
            contracts: state.contracts.clone(),
        };
        bincode::serialize(&legacy).expect("serialize legacy state")
    }

    fn build_linear_chain(chain_id: &str, blocks_to_add: usize) -> pulsedag_core::ChainState {
        let mut state = init_chain_state(chain_id.to_string());
        for i in 1..=blocks_to_add {
            let parent = best_tip_hash(&state);
            let parent_timestamp = state
                .dag
                .blocks
                .get(&parent)
                .map(|block| block.header.timestamp)
                .unwrap_or(0);
            let mut block = build_candidate_block(
                vec![parent],
                i as u64,
                pulsedag_core::expected_difficulty(&state),
                vec![build_coinbase_transaction("miner", 50, i as u64)],
            );
            block.header.timestamp = parent_timestamp.saturating_add(60).max(1);
            refresh_block_consensus_ids_with_state(&mut block, &state)
                .expect("prepare and mine state-aware test block");
            accept_block(block, &mut state, AcceptSource::LocalMining).expect("accept mined block");
        }
        state
    }

    fn persist_all_blocks(storage: &Storage, state: &pulsedag_core::ChainState) {
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|block| block.header.height);
        for block in blocks {
            storage.persist_block(&block).expect("persist block");
        }
    }

    fn append_test_block(
        state: &mut pulsedag_core::ChainState,
        parents: Vec<Hash>,
        height: u64,
    ) -> Block {
        let newest_parent_timestamp = parents
            .iter()
            .filter_map(|parent| state.dag.blocks.get(parent))
            .map(|block| block.header.timestamp)
            .max()
            .unwrap_or(0);
        let coinbase_nonce = height
            .saturating_mul(1_000)
            .saturating_add(state.dag.blocks.len() as u64);
        let mut block = build_candidate_block(
            parents,
            height,
            pulsedag_core::expected_difficulty(state),
            vec![build_coinbase_transaction("miner", 50, coinbase_nonce)],
        );
        block.header.timestamp = newest_parent_timestamp.saturating_add(60).max(1);
        refresh_block_consensus_ids_with_state(&mut block, state)
            .expect("prepare and mine state-aware test block");
        accept_block(block.clone(), state, AcceptSource::LocalMining).expect("accept block");
        block
    }

    #[test]
    fn persist_block_and_chain_state_round_trips_genesis() {
        let path = temp_db_path("atomic-round-trip");
        let storage = Storage::open(&path).expect("open storage");
        let state = init_chain_state("testnet".to_string());
        let genesis = state
            .dag
            .blocks
            .get(&best_tip_hash(&state))
            .cloned()
            .expect("genesis block");

        storage
            .persist_block_and_chain_state(&genesis, &state)
            .expect("persist atomically");

        let loaded_state = storage
            .load_chain_state()
            .expect("load chain state")
            .expect("snapshot present");
        let loaded_block = storage
            .get_block(&genesis.hash)
            .expect("get block")
            .expect("block present");

        assert_eq!(best_tip_hash(&loaded_state), best_tip_hash(&state));
        assert_eq!(loaded_state.dag.best_height, state.dag.best_height);
        assert_eq!(loaded_block.hash, genesis.hash);
        assert_eq!(loaded_block.header.height, genesis.header.height);
        assert!(storage
            .snapshot_captured_at_unix()
            .expect("snapshot metadata")
            .is_some());

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn accepted_block_and_snapshot_advance_coherently() {
        let path = temp_db_path("accepted-coherent");
        let storage = Storage::open(&path).expect("open storage");
        let mut state = init_chain_state("testnet".to_string());
        let genesis = state
            .dag
            .blocks
            .get(&best_tip_hash(&state))
            .cloned()
            .expect("genesis block");
        storage
            .persist_block_and_chain_state(&genesis, &state)
            .expect("persist genesis");

        let mut block = build_candidate_block(
            vec![best_tip_hash(&state)],
            1,
            1,
            vec![build_coinbase_transaction("miner", 50, 1)],
        );
        refresh_block_consensus_ids_with_state(&mut block, &state)
            .expect("prepare state root for test block");
        let (header, mined, _, _) = dev_mine_header(block.header.clone(), 25_000);
        assert!(mined, "failed to mine test block");
        block.header = header;
        refresh_block_consensus_ids(&mut block);
        accept_block(block.clone(), &mut state, AcceptSource::LocalMining).expect("accept block");

        storage
            .persist_block_and_chain_state(&block, &state)
            .expect("persist accepted block + snapshot");

        let snapshot = storage
            .load_chain_state()
            .expect("load snapshot")
            .expect("snapshot present");
        let persisted_block = storage
            .get_block(&block.hash)
            .expect("get block")
            .expect("block present");
        assert_eq!(snapshot.dag.best_height, persisted_block.header.height);
        assert_eq!(best_tip_hash(&snapshot), persisted_block.hash);

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn simulated_interruption_before_atomic_write_leaves_no_partial_advancement() {
        let path = temp_db_path("atomic-interruption");
        let storage = Storage::open(&path).expect("open storage");
        let mut state = init_chain_state("testnet".to_string());
        let genesis = state
            .dag
            .blocks
            .get(&best_tip_hash(&state))
            .cloned()
            .expect("genesis block");
        storage
            .persist_block_and_chain_state(&genesis, &state)
            .expect("persist genesis");
        let snapshot_before = storage
            .load_chain_state()
            .expect("load snapshot before")
            .expect("snapshot before present");

        let mut block = build_candidate_block(
            vec![best_tip_hash(&state)],
            1,
            1,
            vec![build_coinbase_transaction("miner", 50, 1)],
        );
        refresh_block_consensus_ids_with_state(&mut block, &state)
            .expect("prepare state root for test block");
        let (header, mined, _, _) = dev_mine_header(block.header.clone(), 25_000);
        assert!(mined, "failed to mine test block");
        block.header = header;
        refresh_block_consensus_ids(&mut block);
        accept_block(block.clone(), &mut state, AcceptSource::LocalMining).expect("accept block");

        let err = storage
            .persist_block_and_chain_state_with_write(&block, &state, |_db, _batch| {
                Err(pulsedag_core::errors::PulseError::StorageError(
                    "simulated interruption".to_string(),
                ))
            })
            .expect_err("simulated interruption must fail before write");
        assert!(
            err.to_string().contains("simulated interruption"),
            "unexpected error: {err}"
        );
        assert!(
            storage
                .get_block(&block.hash)
                .expect("read block")
                .is_none(),
            "block must not persist on interrupted atomic write"
        );
        let snapshot_after = storage
            .load_chain_state()
            .expect("load snapshot after")
            .expect("snapshot after present");
        assert_eq!(
            best_tip_hash(&snapshot_before),
            best_tip_hash(&snapshot_after)
        );
        assert_eq!(
            snapshot_before.dag.best_height,
            snapshot_after.dag.best_height
        );

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn adopted_block_batch_and_snapshot_advance_atomically() {
        let path = temp_db_path("adopted-batch-round-trip");
        let storage = Storage::open(&path).expect("open storage");
        let mut state = init_chain_state("testnet".to_string());
        let genesis = state
            .dag
            .blocks
            .get(&best_tip_hash(&state))
            .cloned()
            .expect("genesis block");
        storage
            .persist_block_and_chain_state(&genesis, &state)
            .expect("persist genesis");

        let block1 = append_test_block(&mut state, vec![genesis.hash.clone()], 1);
        let block2 = append_test_block(&mut state, vec![block1.hash.clone()], 2);
        storage
            .persist_blocks_and_chain_state(&[block1.clone(), block2.clone()], &state)
            .expect("persist adopted batch");

        assert!(storage
            .get_block(&block1.hash)
            .expect("block1 lookup")
            .is_some());
        assert!(storage
            .get_block(&block2.hash)
            .expect("block2 lookup")
            .is_some());
        let snapshot = storage
            .load_chain_state()
            .expect("load snapshot")
            .expect("snapshot present");
        assert_eq!(snapshot.dag.best_height, 2);
        assert_eq!(best_tip_hash(&snapshot), block2.hash);

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn adopted_block_batch_failure_leaves_blocks_and_snapshot_unchanged() {
        let path = temp_db_path("adopted-batch-interruption");
        let storage = Storage::open(&path).expect("open storage");
        let mut state = init_chain_state("testnet".to_string());
        let genesis = state
            .dag
            .blocks
            .get(&best_tip_hash(&state))
            .cloned()
            .expect("genesis block");
        storage
            .persist_block_and_chain_state(&genesis, &state)
            .expect("persist genesis");
        let snapshot_before = storage
            .load_chain_state()
            .expect("load snapshot before")
            .expect("snapshot before present");

        let block1 = append_test_block(&mut state, vec![genesis.hash.clone()], 1);
        let block2 = append_test_block(&mut state, vec![block1.hash.clone()], 2);
        let err = storage
            .persist_blocks_and_chain_state_with_write(
                &[block1.clone(), block2.clone()],
                &state,
                |_db, _batch| {
                    Err(PulseError::StorageError(
                        "simulated adopted batch interruption".to_string(),
                    ))
                },
            )
            .expect_err("batch interruption must fail");
        assert!(err
            .to_string()
            .contains("simulated adopted batch interruption"));
        assert!(storage
            .get_block(&block1.hash)
            .expect("block1 lookup")
            .is_none());
        assert!(storage
            .get_block(&block2.hash)
            .expect("block2 lookup")
            .is_none());
        let snapshot_after = storage
            .load_chain_state()
            .expect("load snapshot after")
            .expect("snapshot after present");
        assert_eq!(
            snapshot_after.dag.best_height,
            snapshot_before.dag.best_height
        );
        assert_eq!(
            best_tip_hash(&snapshot_after),
            best_tip_hash(&snapshot_before)
        );

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn restart_recovers_cleanly_from_legacy_partial_persisted_advancement() {
        let path = temp_db_path("restart-recovers-partial");
        let storage = Storage::open(&path).expect("open storage");
        let mut state = init_chain_state("testnet".to_string());
        let genesis = state
            .dag
            .blocks
            .get(&best_tip_hash(&state))
            .cloned()
            .expect("genesis block");
        storage
            .persist_block_and_chain_state(&genesis, &state)
            .expect("persist genesis");

        let mut block = build_candidate_block(
            vec![best_tip_hash(&state)],
            1,
            1,
            vec![build_coinbase_transaction("miner", 50, 1)],
        );
        refresh_block_consensus_ids_with_state(&mut block, &state)
            .expect("prepare state root for test block");
        let (header, mined, _, _) = dev_mine_header(block.header.clone(), 25_000);
        assert!(mined, "failed to mine test block");
        block.header = header;
        refresh_block_consensus_ids(&mut block);
        accept_block(block.clone(), &mut state, AcceptSource::LocalMining).expect("accept block");

        storage
            .persist_block(&block)
            .expect("simulate legacy partial persistence");

        let rebuilt = storage
            .replay_blocks_or_init("testnet".to_string())
            .expect("restart recovery should repair partial advancement");
        assert_eq!(rebuilt.dag.best_height, 1);
        assert_eq!(best_tip_hash(&rebuilt), block.hash);
        let persisted_snapshot = storage
            .load_chain_state()
            .expect("load repaired snapshot")
            .expect("snapshot should exist");
        assert_eq!(best_tip_hash(&persisted_snapshot), block.hash);

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn accepted_block_atomic_persistence_path_has_no_regression() {
        let path = temp_db_path("atomic-path-regression");
        let storage = Storage::open(&path).expect("open storage");
        let mut state = init_chain_state("testnet".to_string());
        let genesis = state
            .dag
            .blocks
            .get(&best_tip_hash(&state))
            .cloned()
            .expect("genesis block");
        storage
            .persist_block_and_chain_state(&genesis, &state)
            .expect("persist genesis");

        for height in 1..=3 {
            let parent = best_tip_hash(&state);
            let parent_timestamp = state
                .dag
                .blocks
                .get(&parent)
                .map(|block| block.header.timestamp)
                .unwrap_or(0);
            let mut block = build_candidate_block(
                vec![parent],
                height,
                pulsedag_core::expected_difficulty(&state),
                vec![build_coinbase_transaction("miner", 50, height)],
            );
            block.header.timestamp = parent_timestamp.saturating_add(60).max(1);
            refresh_block_consensus_ids_with_state(&mut block, &state)
                .expect("prepare and mine state-aware test block");
            accept_block(block.clone(), &mut state, AcceptSource::LocalMining)
                .expect("accept block");
            storage
                .persist_block_and_chain_state(&block, &state)
                .expect("persist block + snapshot");
        }

        drop(storage);
        let reopened = Storage::open(&path).expect("reopen storage");
        let snapshot = reopened
            .load_chain_state()
            .expect("load snapshot")
            .expect("snapshot present");
        let blocks = reopened.list_blocks().expect("list blocks");
        assert_eq!(snapshot.dag.best_height, 3);
        assert_eq!(
            blocks.len(),
            4,
            "genesis + 3 accepted blocks should persist"
        );
        assert!(blocks
            .iter()
            .any(|b| b.hash == best_tip_hash(&snapshot)
                && b.header.height == snapshot.dag.best_height));

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn block_commit_invariant_snapshot_identifies_extra_persisted_hash_and_source() {
        let path = temp_db_path("block-commit-invariant-extra");
        let storage = Storage::open(&path).expect("open storage");
        let state = init_chain_state("testnet".to_string());
        let genesis = state.dag.blocks.values().next().cloned().expect("genesis");
        storage
            .persist_block_and_chain_state(&genesis, &state)
            .expect("persist genesis");
        let extra = build_candidate_block(
            vec!["missing-parent".into()],
            1,
            1,
            vec![build_coinbase_transaction("miner", 50, 98)],
        );
        storage
            .persist_block(&extra)
            .expect("simulate legacy rejected/staged block leak into accepted storage");

        let report = storage
            .verify_accepted_storage_invariants(&state)
            .expect("coherent invariant snapshot");

        assert!(!report.is_ok());
        assert_eq!(report.storage_only_hashes, vec![extra.hash.clone()]);
        assert_eq!(
            report.mismatch_acceptance_sources.get(&extra.hash),
            Some(&"persisted_accepted_unreferenced".to_string())
        );
        assert_eq!(report.memory_only_hashes, Vec::<Hash>::new());
        assert_eq!(
            report.in_memory_accepted_hashes.len(),
            state.dag.blocks.len()
        );
        assert_eq!(
            report.persisted_accepted_hashes.len(),
            state.dag.blocks.len() + 1
        );

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn block_commit_missing_parent_stays_out_of_accepted_storage() {
        let path = temp_db_path("block-commit-missing-parent");
        let storage = Storage::open(&path).expect("open storage");
        let state = init_chain_state("testnet".to_string());
        let genesis = state.dag.blocks.values().next().cloned().expect("genesis");
        storage
            .persist_block_and_chain_state(&genesis, &state)
            .expect("persist genesis");
        let missing_parent = build_candidate_block(
            vec!["missing-parent".into()],
            1,
            1,
            vec![build_coinbase_transaction("miner", 50, 99)],
        );

        storage
            .persist_staged_orphan_block(&missing_parent)
            .expect("stage orphan separately");

        assert_eq!(storage.block_count().expect("accepted count"), 1);
        assert_eq!(
            storage
                .verify_accepted_storage_invariants(&state)
                .expect("invariants")
                .accepted_storage_count,
            state.dag.blocks.len()
        );

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn block_commit_failure_leaves_memory_and_storage_unchanged() {
        let path = temp_db_path("block-commit-failure");
        let storage = Storage::open(&path).expect("open storage");
        let mut state = init_chain_state("testnet".to_string());
        let genesis = state.dag.blocks.values().next().cloned().expect("genesis");
        storage
            .persist_block_and_chain_state(&genesis, &state)
            .expect("persist genesis");
        let before_state = state.clone();
        let before_count = storage.block_count().expect("before count");
        let before_failures = BLOCK_COMMIT_BATCH_FAILED_TOTAL.load(Ordering::Relaxed);
        let mut block = build_candidate_block(
            vec![best_tip_hash(&state)],
            1,
            1,
            vec![build_coinbase_transaction("miner", 50, 100)],
        );
        refresh_block_consensus_ids_with_state(&mut block, &state).expect("state root");
        accept_block(block.clone(), &mut state, AcceptSource::LocalMining).expect("accept in temp");
        let prepared = state.clone();
        state = before_state.clone();

        let err = storage
            .persist_block_and_chain_state_with_write(&block, &prepared, |_db, _batch| {
                Err(PulseError::StorageError("injected write failure".into()))
            })
            .expect_err("write should fail");
        assert!(err.to_string().contains("injected write failure"));
        assert_eq!(state.dag.blocks.len(), before_state.dag.blocks.len());
        assert_eq!(storage.block_count().expect("after count"), before_count);
        assert_eq!(
            BLOCK_COMMIT_BATCH_FAILED_TOTAL.load(Ordering::Relaxed),
            before_failures + 1
        );

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn block_commit_startup_reconciliation_quarantines_unreferenced_accepted_record() {
        let path = temp_db_path("block-commit-startup-reconcile");
        {
            let storage = Storage::open(&path).expect("open storage");
            let mut state = init_chain_state("testnet".to_string());
            let genesis = state.dag.blocks.values().next().cloned().expect("genesis");
            storage
                .persist_block_and_chain_state(&genesis, &state)
                .expect("persist genesis");
            let mut block = build_candidate_block(
                vec![best_tip_hash(&state)],
                1,
                1,
                vec![build_coinbase_transaction("miner", 50, 101)],
            );
            refresh_block_consensus_ids_with_state(&mut block, &state).expect("state root");
            accept_block(block.clone(), &mut state, AcceptSource::LocalMining).expect("accept");
            storage
                .persist_block(&block)
                .expect("simulate legacy orphaned accepted record");
            assert_eq!(storage.block_count().expect("legacy count"), 2);
        }

        let before = STARTUP_STORAGE_RECONCILIATION_TOTAL.load(Ordering::Relaxed);
        let reopened = Storage::open(&path).expect("reopen reconciles");
        assert_eq!(reopened.block_count().expect("repaired count"), 1);
        assert_eq!(
            STARTUP_STORAGE_RECONCILIATION_TOTAL.load(Ordering::Relaxed),
            before + 1
        );

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn block_commit_invariants_detect_and_count_mismatch() {
        let path = temp_db_path("block-commit-invariant-mismatch");
        let storage = Storage::open(&path).expect("open storage");
        let state = init_chain_state("testnet".to_string());
        let before = ACCEPTED_STORAGE_MEMORY_MISMATCH_TOTAL.load(Ordering::Relaxed);
        let report = storage
            .verify_accepted_storage_invariants(&state)
            .expect("invariants");
        assert!(!report.is_ok());
        assert_eq!(report.memory_only_hashes.len(), state.dag.blocks.len());
        assert_eq!(
            ACCEPTED_STORAGE_MEMORY_MISMATCH_TOTAL.load(Ordering::Relaxed),
            before + 1
        );

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn persist_chain_state_still_supports_snapshot_only_updates() {
        let path = temp_db_path("snapshot-only");
        let storage = Storage::open(&path).expect("open storage");
        let state = init_chain_state("testnet".to_string());

        storage
            .persist_chain_state(&state)
            .expect("persist chain state only");

        let loaded_state = storage
            .load_chain_state()
            .expect("load chain state")
            .expect("snapshot present");
        let blocks = storage.list_blocks().expect("list blocks");

        assert_eq!(best_tip_hash(&loaded_state), best_tip_hash(&state));
        assert!(blocks.is_empty());
        assert!(storage
            .snapshot_captured_at_unix()
            .expect("snapshot metadata")
            .is_some());

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn load_or_init_genesis_persists_block_and_snapshot() {
        let path = temp_db_path("genesis-init");
        let storage = Storage::open(&path).expect("open storage");

        let state = storage
            .load_or_init_genesis("testnet".to_string())
            .expect("load or init genesis");
        let blocks = storage.list_blocks().expect("list blocks");

        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].hash, best_tip_hash(&state));
        assert!(storage
            .load_chain_state()
            .expect("load chain state")
            .is_some());
        assert!(storage
            .snapshot_captured_at_unix()
            .expect("snapshot metadata")
            .is_some());

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn load_or_init_genesis_replays_blocks_when_legacy_snapshot_truncates() {
        let path = temp_db_path("legacy-snapshot-fallback");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 3);
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|b| b.header.height);
        for block in &blocks {
            storage.persist_block(block).expect("persist block");
        }

        let meta_cf = storage.db.cf_handle("meta").expect("meta cf");
        storage
            .db
            .put_cf(&meta_cf, CHAIN_STATE_KEY, legacy_chain_state_bytes(&state))
            .expect("write legacy snapshot bytes");

        let rebuilt = storage
            .load_or_init_genesis("testnet".to_string())
            .expect("legacy snapshot must fall back to block replay");
        assert_eq!(rebuilt.dag.best_height, state.dag.best_height);
        assert_eq!(best_tip_hash(&rebuilt), best_tip_hash(&state));
        assert!(rebuilt
            .dag
            .selected_chain
            .iter()
            .any(|hash| hash == &rebuilt.dag.genesis_hash));
        let events = storage.list_runtime_events(25).expect("runtime events");
        assert!(
            events
                .iter()
                .any(|e| e.kind == "startup_snapshot_decode_failed_fallback_full"),
            "expected startup fallback runtime event"
        );

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn replay_blocks_or_init_uses_snapshot_plus_delta_after_prune() {
        let path = temp_db_path("snapshot-plus-delta");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 5);
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|b| b.header.height);

        for block in &blocks {
            storage.persist_block(block).expect("persist block");
        }
        storage
            .persist_chain_state(&state)
            .expect("persist validated snapshot");

        storage
            .prune_blocks_below_height(4)
            .expect("prune old blocks while keeping 4+");

        let rebuilt = storage
            .replay_blocks_or_init("testnet".to_string())
            .expect("rebuild from validated snapshot plus retained delta");
        assert_eq!(rebuilt.dag.best_height, 5);

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn replay_blocks_or_init_rejects_truncated_history_without_snapshot() {
        let path = temp_db_path("reject-truncated-without-snapshot");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 4);
        let mut blocks: Vec<_> = state
            .dag
            .blocks
            .values()
            .filter(|b| b.header.height >= 3)
            .cloned()
            .collect();
        blocks.sort_by_key(|b| b.header.height);

        for block in &blocks {
            storage
                .persist_block(block)
                .expect("persist retained-only blocks");
        }

        let err = storage
            .replay_blocks_or_init("testnet".to_string())
            .expect_err("must reject replay from truncated history without snapshot");
        let message = err.to_string();
        assert!(
            message.contains("missing parent"),
            "expected missing parent error, got: {message}"
        );

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn replay_blocks_or_init_falls_back_when_snapshot_is_corrupt() {
        let path = temp_db_path("fallback-corrupt-snapshot");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 5);
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|b| b.header.height);
        for block in &blocks {
            storage.persist_block(block).expect("persist block");
        }

        let meta_cf = storage.db.cf_handle("meta").expect("meta cf");
        storage
            .db
            .put_cf(&meta_cf, b"chain_state", b"{invalid-bincode")
            .expect("write corrupt snapshot bytes");

        let rebuilt = storage
            .replay_blocks_or_init("testnet".to_string())
            .expect("must fall back to full rebuild");
        assert_eq!(rebuilt.dag.best_height, state.dag.best_height);
        assert_eq!(best_tip_hash(&rebuilt), best_tip_hash(&state));
        assert_eq!(
            storage.list_blocks().expect("list persisted blocks").len(),
            blocks.len()
        );
        let events = storage.list_runtime_events(25).expect("runtime events");
        assert!(
            events
                .iter()
                .any(|e| e.kind == "snapshot_decode_failed_fallback_full"),
            "expected fallback runtime event"
        );

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn replay_blocks_or_init_fails_explicitly_with_corrupt_snapshot_and_no_blocks() {
        let path = temp_db_path("corrupt-snapshot-no-blocks");
        let storage = Storage::open(&path).expect("open storage");
        let meta_cf = storage.db.cf_handle("meta").expect("meta cf");
        storage
            .db
            .put_cf(&meta_cf, b"chain_state", b"corrupt-bytes")
            .expect("write corrupt snapshot bytes");

        let err = storage
            .replay_blocks_or_init("testnet".to_string())
            .expect_err("must fail explicitly when no block replay fallback exists");
        assert!(
            err.to_string().to_lowercase().contains("storage error"),
            "unexpected error message: {err}"
        );
        assert!(
            storage
                .list_blocks()
                .expect("list blocks after failure")
                .is_empty(),
            "no blocks should be mutated by failed replay"
        );

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn restore_drill_snapshot_and_delta_reports_timing_and_preserves_coherence() {
        let path = temp_db_path("restore-drill-report");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 6);
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|b| b.header.height);
        for block in &blocks {
            storage.persist_block(block).expect("persist block");
        }
        storage
            .persist_chain_state(&state)
            .expect("persist baseline snapshot");
        storage
            .prune_blocks_below_height(5)
            .expect("prune history below drill retention");

        let report = storage
            .restore_drill_snapshot_and_delta("testnet".to_string())
            .expect("restore drill should succeed");
        let rebuilt = storage
            .load_chain_state()
            .expect("load state")
            .expect("snapshot should exist");

        assert!(report.used_snapshot);
        assert!(!report.fallback_to_full_rebuild);
        assert_eq!(report.chain_id, "testnet");
        assert_eq!(report.best_height, 6);
        assert_eq!(report.best_tip_hash, best_tip_hash(&state));
        assert!(report.completed_at_unix >= report.started_at_unix);
        assert_eq!(best_tip_hash(&rebuilt), best_tip_hash(&state));
        assert!(report.restore_duration_ms < 30_000);

        let events = storage.list_runtime_events(25).expect("runtime events");
        assert!(
            events.iter().any(|e| e.kind == "restore_drill_completed"),
            "expected restore drill completion event"
        );

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn replay_from_validated_snapshot_and_delta_succeeds_for_valid_restore_inputs() {
        let path = temp_db_path("validated-restore-success");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 5);
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|b| b.header.height);
        for block in &blocks {
            storage.persist_block(block).expect("persist block");
        }
        storage
            .persist_chain_state(&state)
            .expect("persist validated snapshot");

        storage
            .prune_blocks_below_height(4)
            .expect("prune history to exercise snapshot+delta restore");
        let restored = storage
            .replay_from_validated_snapshot_and_delta(Some("testnet"))
            .expect("validated restore should succeed");

        assert_eq!(restored.dag.best_height, state.dag.best_height);
        assert_eq!(best_tip_hash(&restored), best_tip_hash(&state));
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn replay_from_validated_snapshot_and_delta_rejects_incomplete_inputs_safely() {
        let path = temp_db_path("validated-restore-fails-incomplete");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 3);
        storage
            .persist_chain_state(&state)
            .expect("persist validated snapshot");

        let mut invalid_block = build_candidate_block(
            vec!["missing-parent-hash".to_string()],
            state.dag.best_height + 1,
            1,
            vec![build_coinbase_transaction(
                "miner",
                50,
                state.dag.best_height + 1,
            )],
        );
        refresh_block_consensus_ids_with_state(&mut invalid_block, &state)
            .expect("prepare state root for invalid delta block");
        let (header, mined, _, _) = dev_mine_header(invalid_block.header.clone(), 25_000);
        assert!(mined, "failed to mine invalid test block");
        invalid_block.header = header;
        refresh_block_consensus_ids(&mut invalid_block);
        storage
            .persist_block(&invalid_block)
            .expect("persist invalid delta block");

        let err = storage
            .replay_from_validated_snapshot_and_delta(Some("testnet"))
            .expect_err("restore must fail safely on incomplete inputs");
        assert!(
            err.to_string().contains("references missing parent"),
            "unexpected error: {err}"
        );
        let snapshot_after = storage
            .load_chain_state()
            .expect("load snapshot after failed restore")
            .expect("snapshot should still exist");
        assert_eq!(
            snapshot_after.dag.best_height, state.dag.best_height,
            "failed restore must not advance stored snapshot"
        );
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn export_import_snapshot_bundle_round_trip_is_coherent() {
        let source_path = temp_db_path("snapshot-export-source");
        let source = Storage::open(&source_path).expect("open source storage");
        let state = build_linear_chain("testnet", 6);
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|b| b.header.height);
        for block in &blocks {
            source.persist_block(block).expect("persist block");
        }
        source
            .persist_chain_state(&state)
            .expect("persist source snapshot");
        source
            .prune_blocks_below_height(5)
            .expect("prune source history");

        let (bundle, export_report) = source
            .export_snapshot_bundle(Some("testnet"))
            .expect("snapshot export should verify");
        assert!(export_report.restore_guarantees_explicit);
        assert!(export_report.replay_viable);

        let target_path = temp_db_path("snapshot-export-target");
        let target = Storage::open(&target_path).expect("open target storage");
        let import_report = target
            .import_snapshot_bundle(bundle.clone(), Some("testnet"))
            .expect("snapshot import should verify");
        assert!(import_report.restore_guarantees_explicit);

        let restored = target
            .replay_from_validated_snapshot_and_delta(Some("testnet"))
            .expect("imported snapshot should be restorable");
        assert_eq!(restored.dag.best_height, state.dag.best_height);
        assert_eq!(best_tip_hash(&restored), best_tip_hash(&state));
        assert_eq!(
            target
                .snapshot_captured_at_unix()
                .expect("imported anchor timestamp"),
            bundle.snapshot_captured_at_unix
        );

        let _ = std::fs::remove_dir_all(source_path);
        let _ = std::fs::remove_dir_all(target_path);
    }

    #[test]
    fn export_import_workflow_is_repeatable_across_multiple_targets() {
        let source_path = temp_db_path("snapshot-repeatable-source");
        let source = Storage::open(&source_path).expect("open source storage");
        let state = build_linear_chain("testnet", 6);
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|b| b.header.height);
        for block in &blocks {
            source.persist_block(block).expect("persist block");
        }
        source
            .persist_chain_state(&state)
            .expect("persist source snapshot");
        source
            .prune_blocks_below_height(5)
            .expect("prune source history");

        let (bundle, report) = source
            .export_snapshot_bundle(Some("testnet"))
            .expect("export snapshot bundle");
        assert!(report.restore_guarantees_explicit);

        for run in 0..2 {
            let target_path = temp_db_path(&format!("snapshot-repeatable-target-{run}"));
            let target = Storage::open(&target_path).expect("open target storage");
            let import_report = target
                .import_snapshot_bundle(bundle.clone(), Some("testnet"))
                .expect("import snapshot bundle");
            assert!(import_report.restore_guarantees_explicit);
            assert!(import_report.replay_viable);

            let restored = target
                .replay_from_validated_snapshot_and_delta(Some("testnet"))
                .expect("restored from imported snapshot");
            assert_eq!(restored.dag.best_height, state.dag.best_height);
            assert_eq!(best_tip_hash(&restored), best_tip_hash(&state));
            assert_eq!(
                target
                    .snapshot_captured_at_unix()
                    .expect("imported anchor timestamp"),
                bundle.snapshot_captured_at_unix
            );
            let _ = std::fs::remove_dir_all(target_path);
        }

        let _ = std::fs::remove_dir_all(source_path);
    }

    #[test]
    fn verification_signals_are_explicit_for_chain_mismatch() {
        let path = temp_db_path("snapshot-verify-chain-mismatch");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 3);
        let bundle = Storage::snapshot_bundle_for_state(
            state.clone(),
            state.dag.blocks.values().cloned().collect(),
            1,
            Some(1),
            Storage::snapshot_metadata_for_state(&state, 1),
            0,
        );

        let report = storage.verify_snapshot_bundle(&bundle, Some("stagingnet"));
        assert!(!report.restore_guarantees_explicit);
        assert!(!report.chain_id_matches_expected);
        assert_eq!(report.recovery_confidence, "medium");
        assert_eq!(report.issue_count, report.issues.len());
        assert!(report
            .issues
            .iter()
            .any(|i| i.code == "SNAPSHOT_BUNDLE_CHAIN_ID_MISMATCH"));
        let _ = std::fs::remove_dir_all(path);
    }
    #[test]
    fn verify_snapshot_bundle_signals_missing_anchor_explicitly() {
        let path = temp_db_path("snapshot-verify-anchor-missing");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 3);
        let bundle = Storage::snapshot_bundle_for_state(
            state.clone(),
            state.dag.blocks.values().cloned().collect(),
            1,
            None,
            Storage::snapshot_metadata_for_state(&state, 1),
            0,
        );

        let report = storage.verify_snapshot_bundle(&bundle, Some("testnet"));
        assert!(!report.restore_guarantees_explicit);
        assert!(!report.snapshot_anchor_present);
        assert!(report
            .issues
            .iter()
            .any(|i| i.code == "SNAPSHOT_BUNDLE_ANCHOR_MISSING"));
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn snapshot_verification_generation_changed_discards_lineage_failure_for_retry() {
        let path = temp_db_path("snapshot-generation-changed-retry");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 3);
        let mut persisted = state.dag.blocks.values().cloned().collect::<Vec<_>>();
        let mut newer = persisted
            .iter()
            .find(|block| block.header.height == 2)
            .cloned()
            .expect("height two block");
        newer.hash = "newer-generation-side-dag".to_string();
        persisted.push(newer);
        let mut bundle = Storage::snapshot_bundle_for_state(
            state.clone(),
            persisted,
            1,
            Some(1),
            Storage::snapshot_metadata_for_state(&state, 1),
            storage
                .accepted_storage_generation()
                .expect("storage generation"),
        );
        bundle.delta_start_generation = 1;
        bundle.delta_end_generation = 2;

        let report = storage.verify_snapshot_bundle(&bundle, Some("testnet"));
        assert!(report.verification_generation_changed);
        assert!(report
            .issues
            .iter()
            .any(|issue| issue.code == "SNAPSHOT_BUNDLE_VERIFICATION_GENERATION_CHANGED"));
        assert!(!report
            .issues
            .iter()
            .any(|issue| issue.code == "SNAPSHOT_BUNDLE_DELTA_NOT_IN_SNAPSHOT"));
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn snapshot_verification_stable_missing_hash_is_real_failure() {
        let path = temp_db_path("snapshot-stable-missing-hash");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 3);
        let mut snapshot = state.clone();
        let missing = snapshot
            .dag
            .blocks
            .iter()
            .find(|(_, block)| block.header.height == 2)
            .map(|(hash, _)| hash.clone())
            .expect("height two hash");
        snapshot.dag.blocks.remove(&missing);
        let bundle = Storage::snapshot_bundle_for_state(
            snapshot,
            state.dag.blocks.values().cloned().collect(),
            1,
            Some(1),
            Storage::snapshot_metadata_for_state(&state, 1),
            storage
                .accepted_storage_generation()
                .expect("storage generation"),
        );

        let before = SNAPSHOT_VERIFICATION_STABLE_FAILURE_TOTAL.load(Ordering::Relaxed);
        let report = storage.verify_snapshot_bundle(&bundle, Some("testnet"));
        assert!(!report.verification_generation_changed);
        assert!(!report.restore_guarantees_explicit);
        assert!(report.issues.iter().any(|issue| issue.code
            == "SNAPSHOT_BUNDLE_DELTA_NOT_IN_SNAPSHOT"
            && issue.message.contains(&missing)));
        assert!(SNAPSHOT_VERIFICATION_STABLE_FAILURE_TOTAL.load(Ordering::Relaxed) > before);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn snapshot_verification_newer_delta_side_dag_is_not_snapshot_corruption() {
        let path = temp_db_path("snapshot-newer-side-dag");
        let storage = Storage::open(&path).expect("open storage");
        let snapshot = build_linear_chain("testnet", 2);
        let mut final_state = snapshot.clone();
        let parent = best_tip_hash(&snapshot);
        let parent_timestamp = snapshot
            .dag
            .blocks
            .get(&parent)
            .map(|block| block.header.timestamp)
            .unwrap_or(0);
        let mut side = build_candidate_block(
            vec![parent],
            3,
            pulsedag_core::expected_difficulty(&snapshot),
            vec![build_coinbase_transaction("side", 50, 30)],
        );
        side.header.timestamp = parent_timestamp.saturating_add(60).max(1);
        refresh_block_consensus_ids_with_state(&mut side, &final_state)
            .expect("prepare and mine side block");
        accept_block(side.clone(), &mut final_state, AcceptSource::LocalMining)
            .expect("accept side block");
        let bundle = Storage::snapshot_bundle_for_state(
            snapshot.clone(),
            vec![side],
            1,
            Some(1),
            Storage::snapshot_metadata_for_state(&snapshot, 1),
            storage
                .accepted_storage_generation()
                .expect("storage generation"),
        );

        let report = storage.verify_snapshot_bundle(&bundle, Some("testnet"));
        assert!(!report
            .issues
            .iter()
            .any(|issue| issue.code == "SNAPSHOT_BUNDLE_DELTA_NOT_IN_SNAPSHOT"));
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn restore_drill_preserves_recovery_entrypoint_coherence() {
        let path = temp_db_path("restore-drill-recovery-coherent");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 6);
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|b| b.header.height);
        for block in &blocks {
            storage.persist_block(block).expect("persist block");
        }
        storage
            .persist_chain_state(&state)
            .expect("persist baseline snapshot");
        storage
            .prune_blocks_below_height(5)
            .expect("retain snapshot + delta window");

        let report = storage
            .restore_drill_snapshot_and_delta("testnet".to_string())
            .expect("restore drill must succeed");
        assert!(report.used_snapshot);
        assert!(!report.fallback_to_full_rebuild);

        let restarted = storage
            .replay_blocks_or_init("testnet".to_string())
            .expect("normal recovery entrypoint should remain coherent after restore");
        assert_eq!(restarted.dag.best_height, state.dag.best_height);
        assert_eq!(best_tip_hash(&restarted), best_tip_hash(&state));
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn restore_drill_repeated_runs_produce_coherent_timing_evidence() {
        let path = temp_db_path("restore-drill-repeatability");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 7);
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|b| b.header.height);
        for block in &blocks {
            storage.persist_block(block).expect("persist block");
        }
        storage
            .persist_chain_state(&state)
            .expect("persist baseline snapshot");
        storage
            .prune_blocks_below_height(6)
            .expect("retain snapshot plus compact rollback/delta window");

        let mut reports = Vec::new();
        for _ in 0..3 {
            let report = storage
                .restore_drill_snapshot_and_delta("testnet".to_string())
                .expect("repeat restore drill run should succeed");
            reports.push(report);
        }

        assert_eq!(reports.len(), 3);
        for report in &reports {
            assert_eq!(report.chain_id, "testnet");
            assert!(report.used_snapshot);
            assert!(!report.fallback_to_full_rebuild);
            assert_eq!(report.best_height, state.dag.best_height);
            assert_eq!(report.best_tip_hash, best_tip_hash(&state));
            assert!(report.completed_at_unix >= report.started_at_unix);
            assert!(report.restore_duration_ms < 30_000);
        }
        assert!(reports
            .windows(2)
            .all(|w| w[1].started_at_unix >= w[0].started_at_unix));

        let events = storage.list_runtime_events(50).expect("runtime events");
        let drill_events = events
            .iter()
            .filter(|e| e.kind == "restore_drill_completed")
            .count();
        assert!(
            drill_events >= 3,
            "expected one completion event per repeated drill run"
        );

        let restarted = storage
            .replay_blocks_or_init("testnet".to_string())
            .expect("recovery entrypoint should remain coherent after repeated drill runs");
        assert_eq!(restarted.dag.best_height, state.dag.best_height);
        assert_eq!(best_tip_hash(&restarted), best_tip_hash(&state));
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn audit_confidence_surfaces_align_with_restore_drill_outcome() {
        let path = temp_db_path("audit-confidence-aligns-with-drill");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 6);
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|b| b.header.height);
        for block in &blocks {
            storage.persist_block(block).expect("persist block");
        }
        storage
            .persist_chain_state(&state)
            .expect("persist baseline snapshot");

        let pre_drill = storage
            .audit_state_integrity(Some("testnet"), true)
            .expect("audit before drill");
        assert_eq!(pre_drill.recovery_confidence, "medium");
        assert!(!pre_drill.restore_drill_confirms_recovery);
        assert!(pre_drill.recovery_confidence_non_misleading);
        assert_eq!(pre_drill.confidence_evidence_path, "lineage+deep_replay");

        storage
            .restore_drill_snapshot_and_delta("testnet".to_string())
            .expect("restore drill should succeed");

        let post_drill = storage
            .audit_state_integrity(Some("testnet"), true)
            .expect("audit after drill");
        assert_eq!(post_drill.recovery_confidence, "high");
        assert!(post_drill.restore_drill_confirms_recovery);
        assert!(post_drill.recovery_confidence_non_misleading);
        assert_eq!(
            post_drill.confidence_evidence_path,
            "lineage+deep_replay+restore_drill"
        );
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn replay_blocks_or_init_normal_startup_path_has_no_regression_without_snapshot() {
        let path = temp_db_path("normal-startup-no-regression");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 4);
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|b| b.header.height);
        for block in &blocks {
            storage.persist_block(block).expect("persist block");
        }

        let rebuilt = storage
            .replay_blocks_or_init("testnet".to_string())
            .expect("normal startup replay must still succeed");
        assert_eq!(rebuilt.dag.best_height, state.dag.best_height);
        assert_eq!(best_tip_hash(&rebuilt), best_tip_hash(&state));
        assert!(storage
            .load_chain_state()
            .expect("load restored snapshot")
            .is_some());
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn audit_self_check_detects_inconsistent_snapshot() {
        let path = temp_db_path("audit-detects-inconsistent");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 3);
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|b| b.header.height);
        for block in &blocks {
            storage.persist_block(block).expect("persist block");
        }
        let meta_cf = storage.db.cf_handle("meta").expect("meta cf");
        storage
            .db
            .put_cf(&meta_cf, CHAIN_STATE_KEY, b"corrupt")
            .expect("inject corrupt snapshot");

        let report = storage
            .audit_state_integrity(Some("testnet"), true)
            .expect("run audit");
        assert!(!report.ok);
        assert!(report
            .issues
            .iter()
            .any(|i| i.code == "SNAPSHOT_DECODE_FAILED"));
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn audit_self_check_passes_on_healthy_state() {
        let path = temp_db_path("audit-healthy");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 4);
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|b| b.header.height);
        for block in &blocks {
            storage.persist_block(block).expect("persist block");
        }
        storage
            .persist_chain_state(&state)
            .expect("persist snapshot");

        let report = storage
            .audit_state_integrity(Some("testnet"), true)
            .expect("run audit");
        assert!(report.ok, "issues: {:?}", report.issues);
        assert!(report.issue_count == 0);
        assert!(report.lineage_coherent);
        assert_eq!(report.deep_replay_viable, Some(true));
        assert_eq!(report.recovery_confidence, "medium");
        assert!(report.recovery_confidence_non_misleading);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn snapshot_bundle_lineage_checks_remain_coherent() {
        let path = temp_db_path("snapshot-bundle-lineage-coherent");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 5);
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|b| b.header.height);
        for block in &blocks {
            storage.persist_block(block).expect("persist block");
        }
        storage
            .persist_chain_state(&state)
            .expect("persist snapshot");

        let (_bundle, report) = storage
            .export_snapshot_bundle(Some("testnet"))
            .expect("snapshot export should pass lineage checks");
        assert!(report.lineage_coherent);
        assert!(report.replay_viable);
        assert_eq!(report.lineage_issue_count, 0);
        assert_eq!(report.recovery_confidence, "high");
        assert!(report.restore_guarantees_explicit);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn audit_read_only_path_does_not_mutate_state() {
        let path = temp_db_path("audit-read-only");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 2);
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|b| b.header.height);
        for block in &blocks {
            storage.persist_block(block).expect("persist block");
        }
        storage
            .persist_chain_state(&state)
            .expect("persist snapshot");

        let before_blocks = storage.list_blocks().expect("list before");
        let before_snapshot_ts = storage
            .snapshot_captured_at_unix()
            .expect("snapshot ts before");

        let report = storage
            .audit_state_integrity(Some("testnet"), false)
            .expect("run read-only audit");
        assert!(report.read_only);
        assert_eq!(report.deep_replay_viable, None);
        assert_eq!(report.recovery_confidence, "medium");
        assert!(report.recovery_confidence_non_misleading);
        let after_blocks = storage.list_blocks().expect("list after");
        let after_snapshot_ts = storage
            .snapshot_captured_at_unix()
            .expect("snapshot ts after");
        assert_eq!(before_blocks.len(), after_blocks.len());
        assert_eq!(before_snapshot_ts, after_snapshot_ts);

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn audit_surfaces_reflect_missing_snapshot_anchor_state() {
        let path = temp_db_path("audit-missing-anchor-surface");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 3);
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|b| b.header.height);
        for block in &blocks {
            storage.persist_block(block).expect("persist block");
        }
        storage
            .persist_chain_state(&state)
            .expect("persist snapshot");
        let meta_cf = storage.db.cf_handle("meta").expect("meta cf");
        storage
            .db
            .delete_cf(&meta_cf, SNAPSHOT_CAPTURED_AT_UNIX_KEY)
            .expect("clear snapshot anchor metadata");

        let report = storage
            .audit_state_integrity(Some("testnet"), true)
            .expect("run audit");
        assert!(report.snapshot_exists);
        assert!(!report.snapshot_anchor_present);
        assert_eq!(report.recovery_confidence, "low");
        assert_eq!(report.confidence_evidence_path, "snapshot+anchor");
        assert!(
            report
                .confidence_reason
                .contains("snapshot and anchor metadata"),
            "reason should describe missing anchor constraint"
        );
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn compact_prune_batch_failure_leaves_snapshot_and_blocks_unchanged() {
        let path = temp_db_path("compact-prune-atomic-failure");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 12);
        persist_all_blocks(&storage, &state);
        storage
            .persist_chain_state(&state)
            .expect("persist baseline snapshot");
        let retained_blocks = storage
            .list_blocks()
            .expect("list blocks")
            .into_iter()
            .filter(|block| block.header.height >= 7)
            .collect::<Vec<_>>();
        let compact = compact_snapshot_to_retained_blocks(state.clone(), &retained_blocks)
            .expect("compact snapshot");
        let retained_hashes = retained_blocks
            .iter()
            .map(|block| block.hash.clone())
            .collect::<BTreeSet<_>>();
        let generation = storage.accepted_storage_generation().expect("generation");
        let before_blocks = storage.list_blocks().expect("before blocks");
        let before_snapshot = storage
            .load_chain_state()
            .expect("load snapshot")
            .expect("snapshot");

        let err = storage
            .commit_compact_prune_with_write(
                &compact,
                &retained_hashes,
                generation,
                |_db, _batch| Err(PulseError::StorageError("injected write failure".into())),
            )
            .expect_err("injected batch failure");
        assert!(err.to_string().contains("injected write failure"));
        assert_eq!(
            storage
                .list_blocks()
                .expect("after blocks")
                .into_iter()
                .map(|block| block.hash)
                .collect::<Vec<_>>(),
            before_blocks
                .into_iter()
                .map(|block| block.hash)
                .collect::<Vec<_>>()
        );
        let after_snapshot = storage
            .load_chain_state()
            .expect("load after snapshot")
            .expect("after snapshot");
        assert_eq!(
            after_snapshot.dag.blocks.len(),
            before_snapshot.dag.blocks.len()
        );
        assert_eq!(
            after_snapshot.dag.best_height,
            before_snapshot.dag.best_height
        );
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn compact_prune_97_to_24_restarts_with_identical_tip_and_state_root() {
        let path = temp_db_path("compact-prune-97-to-24");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 96);
        persist_all_blocks(&storage, &state);
        storage
            .persist_chain_state(&state)
            .expect("persist baseline snapshot");
        assert_eq!(storage.block_count().expect("baseline count"), 97);
        let retained_blocks = storage
            .list_blocks()
            .expect("list blocks")
            .into_iter()
            .filter(|block| block.header.height >= 73)
            .collect::<Vec<_>>();
        assert_eq!(retained_blocks.len(), 24);
        let compact = compact_snapshot_to_retained_blocks(state.clone(), &retained_blocks)
            .expect("compact snapshot");
        let retained_hashes = retained_blocks
            .iter()
            .map(|block| block.hash.clone())
            .collect::<BTreeSet<_>>();
        let generation = storage.accepted_storage_generation().expect("generation");
        let removed = storage
            .commit_compact_prune(&compact, &retained_hashes, generation)
            .expect("atomic compact prune");
        assert_eq!(removed, 73);
        assert_eq!(storage.block_count().expect("retained count"), 24);
        let metadata = storage
            .snapshot_metadata()
            .expect("snapshot metadata")
            .expect("metadata exists");
        assert_eq!(metadata.prune_boundary_height, Some(73));
        assert_eq!(
            metadata.original_genesis_hash.as_deref(),
            Some(state.dag.genesis_hash.as_str())
        );
        assert!(!metadata.omitted_parent_hashes.is_empty());
        assert!(storage
            .chain_anchor_valid(&compact)
            .expect("compact chain anchor"));
        let invariants = storage
            .verify_accepted_storage_invariants(&compact)
            .expect("retained invariants");
        assert!(invariants.is_ok());
        let expected_tip = best_tip_hash(&state);
        let expected_state_root = state.utxo.compute_state_root().expect("state root");
        drop(storage);

        let restarted = Storage::open(&path).expect("restart storage");
        let restored = restarted
            .replay_from_validated_snapshot_and_delta(Some("testnet"))
            .expect("restore compact snapshot");
        assert_eq!(restored.dag.blocks.len(), 24);
        assert_eq!(best_tip_hash(&restored), expected_tip);
        assert_eq!(
            restored
                .utxo
                .compute_state_root()
                .expect("restored state root"),
            expected_state_root
        );
        assert!(pulsedag_core::dag_consistency_issues(&restored).is_empty());
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn prune_safety_plan_preserves_minimum_rollback_window() {
        let path = temp_db_path("prune-safety-min-window");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 20);
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|b| b.header.height);
        for block in &blocks {
            storage.persist_block(block).expect("persist block");
        }
        storage
            .persist_chain_state(&state)
            .expect("persist baseline snapshot");

        let plan = storage
            .plan_prune_with_safety(19, state.dag.best_height, 8)
            .expect("build prune safety plan");
        assert!(plan.can_prune);
        assert_eq!(plan.minimum_safe_keep_from_height, 13);
        assert_eq!(plan.effective_keep_from_height, 13);

        let removed = storage
            .prune_blocks_below_height(plan.effective_keep_from_height)
            .expect("apply safe prune");
        assert!(removed > 0);
        let remaining = storage.list_blocks().expect("list remaining blocks");
        assert!(remaining
            .iter()
            .all(|b| b.header.height >= plan.effective_keep_from_height));
        assert!(remaining
            .iter()
            .any(|b| b.header.height == state.dag.best_height));
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn prune_safety_plan_refuses_when_snapshot_anchor_missing() {
        let path = temp_db_path("prune-safety-missing-anchor");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 6);
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|b| b.header.height);
        for block in &blocks {
            storage.persist_block(block).expect("persist block");
        }
        let plan = storage
            .plan_prune_with_safety(5, state.dag.best_height, 4)
            .expect("build prune safety plan");

        assert!(!plan.can_prune);
        assert!(!plan.safe_restore_anchor_present);
        assert_eq!(
            plan.reason.as_deref(),
            Some("validated snapshot missing"),
            "prune should be deferred until snapshot+anchor exists"
        );
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn prune_safety_retains_recovery_viability_after_cleanup() {
        let path = temp_db_path("prune-safety-recovery-viable");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 12);
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|b| b.header.height);
        for block in &blocks {
            storage.persist_block(block).expect("persist block");
        }
        storage
            .persist_chain_state(&state)
            .expect("persist baseline snapshot");

        let plan = storage
            .plan_prune_with_safety(11, state.dag.best_height, 6)
            .expect("build prune safety plan");
        assert!(plan.can_prune);
        storage
            .prune_blocks_below_height(plan.effective_keep_from_height)
            .expect("prune safely");

        let recovered = storage
            .replay_from_validated_snapshot_and_delta(Some("testnet"))
            .expect("snapshot+delta recovery should stay viable");
        assert_eq!(recovered.dag.best_height, state.dag.best_height);
        assert_eq!(best_tip_hash(&recovered), best_tip_hash(&state));
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn prune_safety_plan_has_no_regression_for_normal_prune_flow() {
        let path = temp_db_path("prune-safety-normal-flow");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 10);
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|b| b.header.height);
        for block in &blocks {
            storage.persist_block(block).expect("persist block");
        }
        storage
            .persist_chain_state(&state)
            .expect("persist baseline snapshot");

        let requested_keep_from = 5;
        let plan = storage
            .plan_prune_with_safety(requested_keep_from, state.dag.best_height, 4)
            .expect("build prune safety plan");
        assert!(plan.can_prune);
        assert_eq!(plan.effective_keep_from_height, requested_keep_from);

        let removed = storage
            .prune_blocks_below_height(plan.effective_keep_from_height)
            .expect("prune with unmodified keep_from");
        assert!(removed > 0);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn non_zero_selected_chain_pruning_reports_retained_set_metrics() {
        let path = temp_db_path("non-zero-retained-prune");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 10);
        persist_all_blocks(&storage, &state);
        storage
            .persist_chain_state(&state)
            .expect("persist selected snapshot state");

        let report = storage
            .prune_blocks_with_retained_set(&state, 8)
            .expect("prune with retained-set model");

        assert!(
            report.blocks_pruned_total > 0,
            "pruning validation must fail closed if all attempted cycles report pruned=0"
        );
        assert_eq!(report.prune_boundary_height, 8);
        assert_eq!(report.selected_blocks_retained, 3);
        assert_eq!(report.finality_window_blocks_retained, 3);
        assert_eq!(
            report.retained_storage_hash_digest,
            report.retained_memory_hash_digest
        );
        assert!(report.storage_only_retained_hashes.is_empty());
        assert!(report.memory_only_retained_hashes.is_empty());

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn side_dag_and_parent_closure_are_retained_inside_finality_window() {
        let path = temp_db_path("side-dag-retained");
        let storage = Storage::open(&path).expect("open storage");
        let mut state = build_linear_chain("testnet", 6);
        let parent_at_height_four = state
            .dag
            .blocks
            .values()
            .find(|block| block.header.height == 4)
            .expect("height four parent")
            .hash
            .clone();
        let mut side = build_candidate_block(
            vec![parent_at_height_four.clone()],
            5,
            1,
            vec![build_coinbase_transaction("side-miner", 50, 5_999)],
        );
        let (header, mined, _, _) = dev_mine_header(side.header.clone(), 25_000);
        assert!(mined, "failed to mine side DAG block");
        side.header = header;
        refresh_block_consensus_ids(&mut side);
        state
            .dag
            .children
            .entry(parent_at_height_four.clone())
            .or_default()
            .push(side.hash.clone());
        state.dag.blocks.insert(side.hash.clone(), side.clone());
        state.dag.tips.insert(side.hash.clone());
        persist_all_blocks(&storage, &state);
        storage
            .persist_chain_state(&state)
            .expect("persist selected snapshot state");

        let report = storage
            .prune_blocks_with_retained_set(&state, 5)
            .expect("prune with side DAG retained");

        assert!(report.blocks_pruned_total > 0);
        assert!(report.side_dag_blocks_retained >= 1);
        assert!(report.parent_closure_blocks_retained >= 1);
        assert!(storage.get_block(&side.hash).expect("read side").is_some());
        assert!(storage
            .get_block(&parent_at_height_four)
            .expect("read parent closure")
            .is_some());
        assert_eq!(
            report.retained_storage_hash_digest,
            report.retained_memory_hash_digest
        );

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn acceptance_racing_prune_keeps_concurrent_child_parent_visible() {
        let path = temp_db_path("accept-racing-prune");
        let storage = Storage::open(&path).expect("open storage");
        let mut state = build_linear_chain("testnet", 7);
        let race_parent_parent = best_tip_hash(&state);
        let race_parent = append_test_block(&mut state, vec![race_parent_parent], 8);
        let child = append_test_block(&mut state, vec![race_parent.hash.clone()], 9);
        persist_all_blocks(&storage, &state);
        storage
            .persist_chain_state(&state)
            .expect("persist selected snapshot state");

        let report = storage
            .prune_blocks_with_retained_set(&state, 8)
            .expect("prune around accepted block");

        assert!(report.blocks_pruned_total > 0);
        assert!(storage
            .get_block(&race_parent.hash)
            .expect("read race parent")
            .is_some());
        assert!(storage
            .get_block(&child.hash)
            .expect("read child")
            .is_some());
        assert!(report.memory_only_retained_hashes.is_empty());
        assert_eq!(
            report.retained_storage_hash_digest,
            report.retained_memory_hash_digest
        );

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn restart_from_snapshot_delta_after_non_zero_prune_matches_tips_and_state_root() {
        let path = temp_db_path("restart-after-non-zero-prune");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 9);
        persist_all_blocks(&storage, &state);
        storage
            .persist_chain_state(&state)
            .expect("persist selected snapshot state");

        let report = storage
            .prune_blocks_with_retained_set(&state, 7)
            .expect("non-zero prune");
        assert!(report.blocks_pruned_total > 0);
        drop(storage);

        let restarted = Storage::open(&path).expect("restart storage");
        let restored = restarted
            .replay_from_validated_snapshot_and_delta(Some("testnet"))
            .expect("restart from snapshot+delta");
        let restored_tip = best_tip_hash(&restored);
        assert_eq!(restored_tip, best_tip_hash(&state));
        assert_eq!(restored.dag.ordered_dag_tip, state.dag.ordered_dag_tip);
        assert_eq!(
            restored
                .dag
                .blocks
                .get(&restored_tip)
                .map(|block| block.header.state_root.clone()),
            state
                .dag
                .blocks
                .get(&best_tip_hash(&state))
                .map(|block| block.header.state_root.clone())
        );
        let restart_report = restarted
            .retained_set_report(&state, 7)
            .expect("retained report after restart");
        assert!(restart_report.memory_only_retained_hashes.is_empty());
        assert!(restart_report.storage_only_retained_hashes.is_empty());

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn offline_catch_up_rejoin_converges_after_retained_segment_recovery() {
        let path = temp_db_path("offline-rejoin-retained-segment");
        let storage = Storage::open(&path).expect("open storage");
        let offline_state = build_linear_chain("testnet", 6);
        persist_all_blocks(&storage, &offline_state);
        storage
            .persist_chain_state(&offline_state)
            .expect("persist offline snapshot state");
        let report = storage
            .prune_blocks_with_retained_set(&offline_state, 5)
            .expect("non-zero prune before offline window");
        assert!(report.blocks_pruned_total > 0);
        drop(storage);

        let mut network_state = offline_state.clone();
        let parent = best_tip_hash(&network_state);
        append_test_block(&mut network_state, vec![parent], 7);
        let parent = best_tip_hash(&network_state);
        append_test_block(&mut network_state, vec![parent], 8);

        let rejoined = Storage::open(&path).expect("restart offline node");
        for block in network_state
            .dag
            .blocks
            .values()
            .filter(|block| block.header.height > offline_state.dag.best_height)
        {
            rejoined
                .persist_block(block)
                .expect("selected-segment recovery persists catch-up block");
        }
        rejoined
            .persist_chain_state(&network_state)
            .expect("selected-tip inventory converged snapshot");
        let caught_up = rejoined
            .replay_from_validated_snapshot_and_delta(Some("testnet"))
            .expect("replay after rejoin");

        assert_eq!(best_tip_hash(&caught_up), best_tip_hash(&network_state));
        assert_eq!(
            caught_up.dag.ordered_dag_tip,
            network_state.dag.ordered_dag_tip
        );

        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn prune_safety_plan_explicitly_caps_to_rollback_window_floor() {
        let path = temp_db_path("prune-safety-explicit-rollback-cap");
        let storage = Storage::open(&path).expect("open storage");
        let state = build_linear_chain("testnet", 18);
        let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
        blocks.sort_by_key(|b| b.header.height);
        for block in &blocks {
            storage.persist_block(block).expect("persist block");
        }
        storage
            .persist_chain_state(&state)
            .expect("persist baseline snapshot");

        let requested_keep_from_height = 17;
        let min_rollback_blocks = 6;
        let plan = storage
            .plan_prune_with_safety(
                requested_keep_from_height,
                state.dag.best_height,
                min_rollback_blocks,
            )
            .expect("build prune safety plan");

        assert!(plan.can_prune);
        assert!(plan.safe_restore_anchor_present);
        assert_eq!(plan.requested_keep_from_height, requested_keep_from_height);
        assert_eq!(plan.best_height, state.dag.best_height);
        assert_eq!(
            plan.minimum_safe_keep_from_height,
            state
                .dag
                .best_height
                .saturating_sub(min_rollback_blocks.saturating_sub(1))
        );
        assert_eq!(
            plan.effective_keep_from_height, plan.minimum_safe_keep_from_height,
            "effective keep_from should be explicitly bounded to preserve rollback floor"
        );
        assert_eq!(plan.reason, None);
        let _ = std::fs::remove_dir_all(path);
    }

    proptest! {
        #[test]
        fn replay_from_snapshot_plus_pruned_blocks_preserves_tip(blocks_to_add in 2usize..6usize, prune_below in 1u64..5u64) {
            let path = temp_db_path("prop-replay-pruned");
            let storage = Storage::open(&path).expect("open storage");
            let state = build_linear_chain("testnet", blocks_to_add);
            let mut blocks: Vec<_> = state.dag.blocks.values().cloned().collect();
            blocks.sort_by_key(|b| b.header.height);
            for block in &blocks {
                storage.persist_block(block).expect("persist block");
            }
            storage.persist_chain_state(&state).expect("persist snapshot");
            storage.prune_blocks_below_height(prune_below).expect("prune old blocks");

            let rebuilt = storage
                .replay_blocks_or_init("testnet".to_string())
                .expect("replay after prune");

            prop_assert_eq!(rebuilt.dag.best_height, state.dag.best_height);
            prop_assert_eq!(best_tip_hash(&rebuilt), best_tip_hash(&state));
            let _ = std::fs::remove_dir_all(path);
        }
    }

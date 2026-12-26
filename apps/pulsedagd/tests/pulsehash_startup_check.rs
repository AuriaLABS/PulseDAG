#![cfg(feature = "pulsehash-study")]

use std::{
    fs,
    path::Path,
    process::{Command, Output},
    time::{SystemTime, UNIX_EPOCH},
};

use pulsedag_core::{
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    header_v3::{compute_block_hash_v3, BlockHeaderV3},
    hybrid_authorization::sign_hybrid,
    ml_dsa_65,
    pqc::{encode_hybrid_public_key_v1, encode_hybrid_signature_v1},
    pulsehash_startup_study::{D8StartupPin, StartupPin},
    ChainBindingV3,
};
use pulsedag_rpc::pulsehash_d8_study::PulseHashD8RpcHistory;
use rocksdb::{Options, WriteOptions, DB};
use serde_json::{json, Value};

const ALGORITHM: &str = "70347c83b67766b02625b5d289c86b4b654600e40d6f2d925cc3f94eab150783";
const WORK_RULE: &str = "aefa0aba21c331ddaa00269f771c4de68d7a646a5543f069f641a5785101eab6";
const GENESIS_TIME: u64 = 1_800_000_000_000_000_001;
const ED_PUBLIC: &str = "772c8a442b7db06e166cfbc1ccbcbcde6f3eba76a4e98ef3ffc519502237d6ef";

const PARENT: &str = "3478850152413d45c93ad4e337e4b6cf61180110eed2c6137b86d836337a70ec";
const GENESIS_HEADER: &str = r#"{"version":3,"parents":[],"timestamp_ns":1800000000000000001,"difficulty":545259519,"nonce":0,"merkle_root":"45ccf13a3c2275dfd95531e5b4d72eb064cb75c0d25d7cdb98330281ebdaeb14","state_root":"2334833c4ac69875a0f39c72c58669152a8244a22a5af3714a23090050cddb4c","blue_score":0,"height":0}"#;
const PARENT_HEADER: &str = r#"{"version":3,"parents":["50b854e057fdbc062e0a062fcc8ecdb24c9ee9b2a3a223053ba4e400b6a0bbd1"],"timestamp_ns":1800000000250000001,"difficulty":545259519,"nonce":0,"merkle_root":"c51b8e1d7ed9a8a073185a3c83eff96f2cb09ff889701a3755bb37f7601008d5","state_root":"fca9269a19c9ab397ba2a8afa4be7fca0c84a07c693f05e22fda4874a86e5506","blue_score":1,"height":1}"#;

const BLOCK: &str = "46b6589638139da9fadb1c5e7cd10ed2b805e9b835c7009487a0a0ef9e5fb019";
const HEADER: &str = r#"{"version":3,"parents":["3478850152413d45c93ad4e337e4b6cf61180110eed2c6137b86d836337a70ec"],"timestamp_ns":1800000000500000001,"difficulty":544327544,"nonce":0,"merkle_root":"ec6c59da4e9bdc2370436348fa0f44e8cdc48471b3c44010872e57d74fdd9c28","state_root":"fca9269a19c9ab397ba2a8afa4be7fca0c84a07c693f05e22fda4874a86e5506","blue_score":2,"height":2}"#;

fn check(path: &Path, history_args: &[&str]) -> Output {
    check_command(path, "--check-pulsehash-startup", history_args)
}

fn check_command(path: &Path, flag: &str, history_args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pulsedagd"))
        .current_dir(path)
        .env(
            "PULSEDAG_PROTOCOL_CONSENSUS_MODE",
            "invalid-mode-for-offline-test",
        )
        .args([flag, "pin.json", "signed.json"])
        .args(history_args)
        .output()
        .unwrap()
}

fn write_signed(path: &Path, payload: &[u8], pq_secret: &[u8]) {
    let signature = sign_hybrid(&[73; 32], pq_secret, payload).unwrap();
    let wire = json!({
        "payload": hex::encode(payload),
        "signature": encode_hybrid_signature_v1(&signature.ed25519, &signature.ml_dsa_65).unwrap(),
    });
    fs::write(path.join("signed.json"), serde_json::to_vec(&wire).unwrap()).unwrap();
}

#[test]
fn pulsehash_startup_check_exits_before_daemon_config() {
    let rows: Value = serde_json::from_str(include_str!(
        "../../../docs/fixtures/pulsehash_v1_1_mixed_d8.json"
    ))
    .unwrap();
    let row = &rows[0];
    let chain = row["chain"].as_str().unwrap();
    let genesis = row["genesis"].as_str().unwrap();
    let config_hex = row["config"].as_str().unwrap();
    let raw = |value: &str| hex::decode(value).unwrap().try_into().unwrap();
    let algorithm = raw(ALGORITHM);
    let work = raw(WORK_RULE);
    let config = raw(config_hex);
    let binding = ChainBindingV3::new(chain, raw(genesis)).unwrap();
    let trusted =
        D8StartupPin::new(binding.clone(), algorithm, work, config, GENESIS_TIME).unwrap();
    let (pq_public, pq_secret) = ml_dsa_65::keygen_from_seed(&[89; 32]);
    let authority =
        encode_hybrid_public_key_v1(&hex::decode(ED_PUBLIC).unwrap(), &pq_public).unwrap();
    let local_json = json!({
        "chain_id": chain,
        "genesis": genesis,
        "algorithm_digest": ALGORITHM,
        "work_rule_digest": WORK_RULE,
        "config_digest": config_hex,
        "genesis_timestamp_ns": GENESIS_TIME,
        "authority": authority,
    });

    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let dir = std::env::temp_dir().join(format!(
        "pulsedagd-pulsehash-startup-{}-{}",
        std::process::id(),
        now.as_nanos()
    ));
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("pin.json"),
        serde_json::to_vec(&local_json).unwrap(),
    )
    .unwrap();
    write_signed(&dir, trusted.payload(), &pq_secret);
    let accepted = check(&dir, &[]);

    let old = StartupPin::new(binding, algorithm, config).unwrap();
    write_signed(&dir, old.payload(), &pq_secret);
    let old_domain = check(&dir, &[]);
    assert!(!old_domain.status.success());
    assert!(String::from_utf8_lossy(&old_domain.stderr).contains("failed local pin authentication"));
    write_signed(&dir, trusted.payload(), &pq_secret);
    for field in ["work_rule_digest", "genesis_timestamp_ns"] {
        let mut changed = local_json.clone();
        changed[field] = if field == "work_rule_digest" {
            json!("77".repeat(32))
        } else {
            json!(GENESIS_TIME + 1)
        };
        fs::write(dir.join("pin.json"), serde_json::to_vec(&changed).unwrap()).unwrap();
        let rejected = check(&dir, &[]);
        assert!(!rejected.status.success());
        assert!(String::from_utf8_lossy(&rejected.stderr).contains("local identity or genesis pin"));
    }
    fs::write(
        dir.join("pin.json"),
        serde_json::to_vec(&local_json).unwrap(),
    )
    .unwrap();

    let history_args = ["history.json", PARENT];
    let write_history = |nonce| {
        let genesis: Value = serde_json::from_str(GENESIS_HEADER).unwrap();
        let mut parent: Value = serde_json::from_str(PARENT_HEADER).unwrap();
        parent["nonce"] = json!(nonce);
        let history = json!({"genesis": genesis, "headers": [parent]});
        fs::write(
            dir.join("history.json"),
            serde_json::to_vec(&history).unwrap(),
        )
        .unwrap();
    };
    write_history(0);
    let restored = check(&dir, &history_args);
    let missing = check(&dir, &["history.json", &"11".repeat(32)]);
    write_history(1);
    let invalid_proof = check(&dir, &history_args);

    let mut options = Options::default();
    options.create_if_missing(true);
    let mut sync = WriteOptions::default();
    sync.set_sync(true);
    let db_path = dir.join("history-db");
    let commit_history = |generation, tip, headers| {
        let db = DB::open(&options, &db_path).unwrap();
        let genesis: Value = serde_json::from_str(GENESIS_HEADER).unwrap();
        let record = json!({
            "generation": generation, "tip": tip, "genesis": genesis, "headers": headers
        });
        db.put_opt(
            "pulsehash-study-history-v1",
            serde_json::to_vec(&record).unwrap(),
            &sync,
        )
        .unwrap();
    };
    let check_db = |tip: &str, generation: &str| {
        check_command(
            &dir,
            "--check-pulsehash-rocksdb",
            &["history-db", tip, generation],
        )
    };
    let parent: Value = serde_json::from_str(PARENT_HEADER).unwrap();
    commit_history(1, PARENT, vec![parent.clone()]);
    let from_disk = check_db(PARENT, "1");
    let wrong_tip = check_db(&"11".repeat(32), "1");

    let history = PulseHashD8RpcHistory::from_rocksdb(&db_path, 1, chain, genesis, PARENT).unwrap();
    let candidate: BlockHeaderV3 = serde_json::from_str(HEADER).unwrap();
    let job = history.prepare_job(&candidate).unwrap();
    let commitment = hex::encode(history.history_commitment(1).unwrap());
    let mut proposal = candidate.clone();
    proposal.nonce = u64::MAX;
    proposal.blue_score = 0;
    proposal.difficulty = 0;
    fs::write(
        dir.join("template.json"),
        serde_json::to_vec(&proposal).unwrap(),
    )
    .unwrap();
    let single = check_command(
        &dir,
        "--check-pulsehash-rocksdb",
        &["history-db", PARENT, "1", "template.json", &commitment],
    );
    assert!(single.status.success(), "{single:?}");
    let result: Value = serde_json::from_slice(&single.stdout).unwrap();
    assert_eq!(
        result["template"],
        serde_json::to_value(&candidate).unwrap()
    );
    proposal.state_root = "invalid".to_owned();
    fs::write(
        dir.join("template.json"),
        serde_json::to_vec(&proposal).unwrap(),
    )
    .unwrap();
    let invalid_root = check_command(
        &dir,
        "--check-pulsehash-rocksdb",
        &["history-db", PARENT, "1", "template.json", &commitment],
    );
    assert!(!invalid_root.status.success());
    assert!(String::from_utf8_lossy(&invalid_root.stderr).contains("commitment roots"));
    let mut solved = candidate;
    solved.nonce = 1;
    assert!(job.accepts_submission(chain, &solved));

    commit_history(
        2,
        BLOCK,
        vec![parent.clone(), serde_json::to_value(&solved).unwrap()],
    );
    let stale_generation = check_db(PARENT, "1");
    let next = PulseHashD8RpcHistory::from_rocksdb(&db_path, 2, chain, genesis, BLOCK).unwrap();
    assert!(next.prepare_job(&solved).is_err());

    let mut corrupt_parent = parent.clone();
    corrupt_parent["nonce"] = json!(1);
    commit_history(3, PARENT, vec![corrupt_parent]);
    let corrupt_disk = check_db(PARENT, "3");

    let merge_fixture: Value = serde_json::from_str(include_str!(
        "../../../docs/fixtures/pulsehash_v1_1_mining_merge_d8.json"
    ))
    .unwrap();
    let merge_id = merge_fixture["merge_id"].as_str().unwrap();
    let parents_commitment = merge_fixture["parents_history_commitment"]
        .as_str()
        .unwrap();
    let merge_commitment = merge_fixture["merge_history_commitment"].as_str().unwrap();
    let sibling = merge_fixture["sibling"].clone();
    commit_history(4, PARENT, vec![sibling.clone(), parent.clone()]);
    let mut proposed = merge_fixture["merge"].clone();
    proposed["blue_score"] = json!(0);
    proposed["difficulty"] = json!(0x20666665_u32);
    proposed["nonce"] = json!(u64::MAX);
    fs::write(
        dir.join("template.json"),
        serde_json::to_vec(&proposed).unwrap(),
    )
    .unwrap();
    let check_template = |tip: &str, generation: &str, commitment: &str| {
        check_command(
            &dir,
            "--check-pulsehash-rocksdb",
            &["history-db", tip, generation, "template.json", commitment],
        )
    };
    let unpinned_template = check_command(
        &dir,
        "--check-pulsehash-rocksdb",
        &["history-db", PARENT, "4", "template.json"],
    );
    let template = check_template(PARENT, "4", parents_commitment);
    assert!(template.status.success(), "{template:?}");
    let result: Value = serde_json::from_slice(&template.stdout).unwrap();
    assert_eq!(result["generation"], json!(4));
    assert_eq!(result["history_commitment"], parents_commitment);
    assert_eq!(result["template"], merge_fixture["merge"]);

    // Keep generation and tip fixed while replacing the sibling with a
    // different valid header. The ordinary history check still passes.
    commit_history(
        4,
        PARENT,
        vec![parent.clone(), serde_json::to_value(&solved).unwrap()],
    );
    let valid_other_history = check_db(PARENT, "4");
    assert!(
        valid_other_history.status.success(),
        "{valid_other_history:?}"
    );
    let replaced_sibling = check_template(PARENT, "4", parents_commitment);

    commit_history(4, PARENT, vec![parent.clone(), sibling.clone()]);
    let reordered = check_template(PARENT, "4", parents_commitment);
    assert!(reordered.status.success(), "{reordered:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&reordered.stdout).unwrap(),
        result
    );

    let expected_commitment = hex::decode(parents_commitment).unwrap().try_into().unwrap();
    let recovered = PulseHashD8RpcHistory::from_rocksdb_pinned(
        &db_path,
        4,
        chain,
        genesis,
        PARENT,
        &expected_commitment,
    )
    .unwrap();
    let template: BlockHeaderV3 = serde_json::from_value(result["template"].clone()).unwrap();
    let job = recovered.prepare_job(&template).unwrap();
    let mut solved_merge = template;
    solved_merge.nonce = merge_fixture["merge_nonce"].as_u64().unwrap();
    assert!(job.accepts_submission(chain, &solved_merge));
    assert_eq!(
        compute_block_hash_v3(&solved_merge, chain).unwrap(),
        merge_id
    );

    commit_history(
        5,
        merge_id,
        vec![serde_json::to_value(solved_merge).unwrap(), sibling, parent],
    );
    let reopened_merge = check_db(merge_id, "5");
    assert!(reopened_merge.status.success(), "{reopened_merge:?}");
    let old_merge_generation = check_template(PARENT, "4", parents_commitment);
    let stale_merge_template = check_template(merge_id, "5", merge_commitment);

    let foreign = dormant_native_genesis_envelope_v3_ns(chain, GENESIS_TIME + 1).unwrap();
    let wrong = ChainBindingV3::new(chain, raw(&foreign.hash)).unwrap();
    let foreign_genesis =
        D8StartupPin::new(wrong, algorithm, work, config, GENESIS_TIME + 1).unwrap();
    write_signed(&dir, foreign_genesis.payload(), &pq_secret);
    let rejected = check(&dir, &[]);

    fs::write(dir.join("signed.json"), vec![b' '; 16 * 1024 + 1]).unwrap();
    let oversized = check(&dir, &[]);
    let files_written = fs::read_dir(&dir).unwrap().count();
    fs::remove_dir_all(&dir).unwrap();

    assert!(accepted.status.success(), "{:?}", accepted);
    let result: Value = serde_json::from_slice(&accepted.stdout).unwrap();
    assert_eq!(
        result,
        json!({"profile_authenticated": true, "chain_id": chain, "genesis": genesis})
    );
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("failed local pin authentication"));
    assert!(!oversized.status.success());
    assert!(String::from_utf8_lossy(&oversized.stderr).contains("exceeds 16384 bytes"));
    assert_eq!(files_written, 5);

    assert!(restored.status.success(), "{:?}", restored);
    let result: Value = serde_json::from_slice(&restored.stdout).unwrap();
    assert_eq!(result["expected_tip"], json!(PARENT));
    assert_eq!(result["next_difficulty_bits"], json!(0x2071c778_u32));
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("tip is absent"));
    assert!(!invalid_proof.status.success());
    let error = String::from_utf8_lossy(&invalid_proof.stderr);
    assert!(error.contains("validate PulseHash D=8 history"));

    assert!(from_disk.status.success(), "{:?}", from_disk);
    let disk: Value = serde_json::from_slice(&from_disk.stdout).unwrap();
    assert_eq!(disk["generation"], json!(1));
    assert_eq!(disk["expected_tip"], result["expected_tip"]);
    assert_eq!(disk["next_difficulty_bits"], result["next_difficulty_bits"]);
    for (output, error) in [
        (unpinned_template, "HISTORY_COMMITMENT"),
        (
            replaced_sibling,
            "unexpected PulseHash study history commitment",
        ),
        (wrong_tip, "unexpected PulseHash study tip"),
        (stale_generation, "unexpected PulseHash study generation"),
        (corrupt_disk, "validate PulseHash D=8 history"),
        (
            old_merge_generation,
            "unexpected PulseHash study generation",
        ),
        (
            stale_merge_template,
            "PulseHash merge job differs from the verified tip",
        ),
    ] {
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains(error));
    }
}

#[test]
fn pulsehash_snapshot_jobs_expire_when_only_generation_changes() {
    let rows: Value = serde_json::from_str(include_str!(
        "../../../docs/fixtures/pulsehash_v1_1_mixed_d8.json"
    ))
    .unwrap();
    let chain = rows[0]["chain"].as_str().unwrap();
    let genesis = rows[0]["genesis"].as_str().unwrap();
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../docs/fixtures/pulsehash_v1_1_mining_merge_d8.json"
    ))
    .unwrap();
    let old_pin: [u8; 32] = hex::decode(fixture["parents_history_commitment"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    // Python hashlib SHA3-256 over the same sorted IDs, with generation 5.
    let new_pin: [u8; 32] =
        hex::decode("eb04e7cbf738fe9f0e529e9b16add6ebdf39aae930793617fbc9a4a7a141d895")
            .unwrap()
            .try_into()
            .unwrap();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let dir = std::env::temp_dir().join(format!(
        "pulsedagd-pulsehash-job-generation-{}-{}",
        std::process::id(),
        now.as_nanos()
    ));
    let mut options = Options::default();
    options.create_if_missing(true);
    let mut sync = WriteOptions::default();
    sync.set_sync(true);
    let parent: Value = serde_json::from_str(PARENT_HEADER).unwrap();
    let sibling = fixture["sibling"].clone();
    let commit = |generation, headers| {
        let db = DB::open(&options, &dir).unwrap();
        let genesis: Value = serde_json::from_str(GENESIS_HEADER).unwrap();
        let record = json!({
            "generation": generation, "tip": PARENT, "genesis": genesis, "headers": headers
        });
        db.put_opt(
            "pulsehash-study-history-v1",
            serde_json::to_vec(&record).unwrap(),
            &sync,
        )
        .unwrap();
    };
    let read = |generation, pin: &[u8; 32]| {
        PulseHashD8RpcHistory::from_rocksdb_pinned(&dir, generation, chain, genesis, PARENT, pin)
            .unwrap()
    };

    commit(4, vec![parent.clone(), sibling.clone()]);
    let unpinned = PulseHashD8RpcHistory::from_rocksdb(&dir, 4, chain, genesis, PARENT).unwrap();
    let header: BlockHeaderV3 = serde_json::from_value(fixture["merge"].clone()).unwrap();
    assert!(unpinned.prepare_snapshot_job(&header).is_err());
    let before = read(4, &old_pin);
    let job = before.prepare_snapshot_job(&header).unwrap();
    let mut solved = header.clone();
    solved.nonce = fixture["merge_nonce"].as_u64().unwrap();
    assert!(before
        .accepts_snapshot_submission(&job, chain, &solved)
        .unwrap());
    assert!(unpinned
        .accepts_snapshot_submission(&job, chain, &solved)
        .is_err());
    assert!(!before
        .accepts_snapshot_submission(&job, "foreign", &solved)
        .unwrap());
    let mut changed = solved.clone();
    changed.timestamp_ns += 1;
    assert!(!before
        .accepts_snapshot_submission(&job, chain, &changed)
        .unwrap());

    commit(4, vec![sibling.clone(), parent.clone()]);
    let reordered = read(4, &old_pin);
    assert!(reordered
        .accepts_snapshot_submission(&job, chain, &solved)
        .unwrap());

    // Identical tip, headers, target and solution. Only the generation advances.
    commit(5, vec![parent, sibling]);
    let current = read(5, &new_pin);
    assert!(!current
        .accepts_snapshot_submission(&job, chain, &solved)
        .unwrap());
    let renewed = current.prepare_snapshot_job(&header).unwrap();
    assert!(current
        .accepts_snapshot_submission(&renewed, chain, &solved)
        .unwrap());
    fs::remove_dir_all(&dir).unwrap();
}

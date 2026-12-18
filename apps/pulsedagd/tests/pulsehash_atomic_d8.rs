#![cfg(feature = "pulsehash-study")]
//! Test-only race in a disposable DB. No node routes or accepted namespaces.

use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    sync::{Barrier, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use pulsedag_core::{
    block_envelope_v3::{BlockEnvelopeV3, DormantNativeHybridBodyBudgetV3},
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    header_v3::BlockHeaderV3,
    native_gd08_hybrid_ordinary_trial_v3::{
        pulsehash::inspect_pulsehash_d8_from_genesis, DormantGd08OrdinaryHypothesisV3,
    },
    pow_v3::pulsehash_cpu_study::CpuProfile,
    ChainBindingV3,
};
use pulsedag_rpc::pulsehash_d8_study::{PulseHashD8RpcHistory, PulseHashD8SnapshotJob};
use pulsedag_storage::PulseHashHybridEnvelopeFrame as Frame;
use rocksdb::{IteratorMode, Options, WriteBatch, WriteOptions, DB};
use serde::Deserialize;
use serde_json::{json, Value};

const HISTORY: &str = "pulsehash-study-history-v1";
const BUDGET: DormantNativeHybridBodyBudgetV3 =
    DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS;
type Rows = BTreeMap<String, Vec<u8>>;

#[derive(Deserialize)]
struct Fixture {
    chain: String,
    root: String,
    genesis: BlockHeaderV3,
    base: Vec<BlockEnvelopeV3>,
    successors: [BlockEnvelopeV3; 2],
    pins: [Value; 3],
}

fn bytes32(s: &str) -> [u8; 32] {
    hex::decode(s).unwrap().try_into().unwrap()
}

fn scan(db: &DB) -> Rows {
    db.iterator(IteratorMode::Start)
        .map(|pair| {
            let (key, value) = pair.unwrap();
            (String::from_utf8(key.to_vec()).unwrap(), value.to_vec())
        })
        .collect()
}

fn sync(db: &DB, rows: &Rows) {
    let mut batch = WriteBatch::default();
    for (key, value) in rows {
        batch.put(key.as_bytes(), value);
    }
    let mut options = WriteOptions::default();
    options.set_sync(true);
    db.write_opt(batch, &options).unwrap();
}

impl Fixture {
    fn pinned(&self, path: &Path, index: usize) -> PulseHashD8RpcHistory {
        let pin = &self.pins[index];
        PulseHashD8RpcHistory::from_rocksdb_pinned(
            path,
            pin["generation"].as_u64().unwrap(),
            &self.chain,
            &self.root,
            pin["tip"].as_str().unwrap(),
            &bytes32(pin["commitment"].as_str().unwrap()),
        )
        .unwrap()
    }

    // Only the six-block initial batch or a single successor is supported.
    // The Rust replay derives every value. The Python pins are assertions.
    fn image(&self, blocks: &[BlockEnvelopeV3], index: usize) -> Rows {
        let generation = match blocks.len() {
            6 => 1,
            7 => 2,
            _ => panic!("unexpected corpus"),
        };
        let genesis =
            dormant_native_genesis_envelope_v3_ns(&self.chain, self.genesis.timestamp_ns).unwrap();
        assert_eq!(genesis.hash, self.root);
        assert_eq!(genesis.header, self.genesis);
        let binding = ChainBindingV3::new(&self.chain, bytes32(&self.root)).unwrap();
        let profile = CpuProfile::new(&self.chain).unwrap();
        let mut corpus = BTreeMap::from([(self.root.clone(), genesis)]);
        let mut rows = Rows::new();
        let mut headers = Vec::new();
        for block in blocks {
            let id = &block.hash;
            assert!(corpus.insert(id.clone(), block.clone()).is_none());
            headers.push(block.header.clone());
            // Fixed spacing keeps all targets at the genesis limit.
            let bits = self.genesis.difficulty;
            let frame = Frame::encode_verified(block, &profile, &binding, bits, BUDGET).unwrap();
            rows.insert(format!("body/{id}"), frame);
            rows.insert(format!("member/{id}"), vec![1]);
        }
        let tip = &blocks.last().unwrap().hash;
        let result = inspect_pulsehash_d8_from_genesis(
            &binding,
            self.genesis.timestamp_ns,
            tip,
            &corpus,
            DormantGd08OrdinaryHypothesisV3::EligibleOnly,
        )
        .unwrap();
        assert_eq!(result.ordinary.balance, 0);
        assert_eq!(result.rewards.issued_atoms, result.rewards.reserved_atoms);
        let history = PulseHashD8RpcHistory::from_headers(
            &self.chain,
            &self.root,
            tip,
            self.genesis.clone(),
            headers.clone(),
        )
        .unwrap();
        let commitment = history.history_commitment(generation).unwrap();
        let meta = json!({
            "generation": generation, "tip": tip, "commitment": hex::encode(commitment),
            "order": result.ordinary.order_digest, "utxo": result.ordinary.state_root,
            "score": result.rewards.economic_score, "supply": result.rewards.issued_atoms,
        });
        assert_eq!(meta, self.pins[index]);
        for claim in result.rewards.positions {
            let value = json!([
                claim.claim,
                claim.beneficiary,
                claim.score,
                claim.settlement_txid,
                claim.subsidy,
                claim.fees,
                claim.reserve,
                claim.economic_maturity_ns
            ]);
            rows.insert(
                format!("reserve/{}", claim.block),
                serde_json::to_vec(&value).unwrap(),
            );
        }
        let record = json!({
            "generation": generation, "tip": tip, "genesis": self.genesis, "headers": headers
        });
        rows.insert(HISTORY.into(), serde_json::to_vec(&record).unwrap());
        rows.insert("head".into(), serde_json::to_vec(&meta).unwrap());
        rows.insert(format!("journal/{tip}"), serde_json::to_vec(&meta).unwrap());
        rows
    }

    fn extend(&self, base: &Rows, index: usize) -> Rows {
        let mut blocks = self.base.clone();
        blocks.push(self.successors[index - 1].clone());
        let mut next = self.image(&blocks, index);
        for (key, old) in base {
            if key.starts_with("journal/") {
                assert!(next.insert(key.clone(), old.clone()).is_none());
            } else if key != HISTORY && key != "head" {
                assert_eq!(&next[key], old);
            }
        }
        next
    }
}

// A single-generation fixture. The only possible inputs are the two
// independently pinned solutions. A submitter cannot supply a row map.
struct Writer<'a> {
    db: DB,
    fixture: &'a Fixture,
    base: &'a Rows,
    history: &'a PulseHashD8RpcHistory,
    job: &'a PulseHashD8SnapshotJob,
    published: Mutex<Option<Rows>>,
}

impl Writer<'_> {
    fn commit(&self, index: usize) -> bool {
        let block = &self.fixture.successors[index - 1];
        let next = self.fixture.extend(self.base, index);
        // Keep the entire base comparison, retained-job check, sync write
        // and publication under the mutex. A panic poisons the writer.
        let mut published = self.published.lock().unwrap();
        if published.as_ref() != Some(self.base) || &scan(&self.db) != self.base {
            return false;
        }
        if !self
            .history
            .accepts_snapshot_submission(self.job, &block.chain_id, &block.header)
            .unwrap()
        {
            return false;
        }
        *published = None;
        sync(&self.db, &next);
        *published = Some(next);
        true
    }
}

#[test]
fn pulsehash_d8_competing_jobs_commit_once_and_replay() {
    let fixture: Fixture = serde_json::from_str(include_str!(
        "../../../docs/fixtures/pulsehash_v1_1_atomic_d8.json"
    ))
    .unwrap();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let path = std::env::temp_dir().join(format!(
        "pulsehash-d8-atomic-{}-{}",
        std::process::id(),
        now.as_nanos()
    ));
    let mut options = Options::default();
    options.create_if_missing(true);
    fs::create_dir(&path).unwrap();
    let base = fixture.image(&fixture.base, 0);
    sync(&DB::open(&options, &path).unwrap(), &base);
    let history = fixture.pinned(&path, 0);
    let template = history
        .build_template(fixture.successors[0].header.clone())
        .unwrap();
    let job = history.prepare_snapshot_job(&template).unwrap();
    for block in &fixture.successors {
        assert!(history
            .accepts_snapshot_submission(&job, &fixture.chain, &block.header)
            .unwrap());
    }
    let writer = Writer {
        db: DB::open(&Options::default(), &path).unwrap(),
        fixture: &fixture,
        base: &base,
        history: &history,
        job: &job,
        published: Mutex::new(Some(base.clone())),
    };
    // A valid solution cannot override a changed durable history under the
    // same published tip. Fail before writing anything, then repair the fixture.
    writer.db.put(HISTORY, b"substitution").unwrap();
    let altered = scan(&writer.db);
    assert!(!writer.commit(1));
    assert_eq!(scan(&writer.db), altered);
    writer.db.put(HISTORY, &base[HISTORY]).unwrap();
    let ready = Barrier::new(2);
    let race = |index| {
        ready.wait();
        writer.commit(index)
    };
    let (a, b) = std::thread::scope(|scope| {
        let first = scope.spawn(|| race(1));
        let second = race(2);
        (first.join().unwrap(), second)
    });
    assert_ne!(a, b);
    let winner = if a { 1 } else { 2 };
    let expected = fixture.extend(&base, winner);
    assert_eq!(writer.published.lock().unwrap().as_ref(), Some(&expected));
    // A fresh job is not published by the database test. The next one must
    // be prepared against the generation that passed durable recovery.
    drop(writer);

    // Check the whole keyspace, including absence of records for the loser.
    // Decode the winning bodies from the reopened database and replay them.
    let db = DB::open_for_read_only(&Options::default(), &path, false).unwrap();
    let recovered = scan(&db);
    assert_eq!(recovered, expected);
    let losing_id = &fixture.successors[2 - winner].hash;
    assert!(!recovered.keys().any(|key| key.ends_with(losing_id)));
    let binding = ChainBindingV3::new(&fixture.chain, bytes32(&fixture.root)).unwrap();
    let profile = CpuProfile::new(&fixture.chain).unwrap();
    let header_record: Value = serde_json::from_slice(&recovered[HISTORY]).unwrap();
    let headers: Vec<BlockHeaderV3> =
        serde_json::from_value(header_record["headers"].clone()).unwrap();
    let mut blocks = Vec::new();
    for header in headers {
        let id = pulsedag_core::header_v3::compute_block_hash_v3(&header, &fixture.chain).unwrap();
        let body = &recovered[&format!("body/{id}")];
        let bits = fixture.genesis.difficulty;
        let frame = Frame::decode_verified(body, &profile, &binding, bits, BUDGET).unwrap();
        assert_eq!(frame.envelope().header, header);
        blocks.push(frame.envelope().clone());
    }
    let replayed = fixture.image(&blocks, winner);
    for (key, value) in replayed {
        assert_eq!(recovered[&key], value);
    }
    drop(db);
    let current = fixture.pinned(&path, winner);
    for block in &fixture.successors {
        assert!(!current
            .accepts_snapshot_submission(&job, &fixture.chain, &block.header)
            .unwrap());
    }
    let mut successor = blocks.last().unwrap().header.clone();
    successor.parents = vec![blocks.last().unwrap().hash.clone()];
    successor.height += 1;
    successor.timestamp_ns += 500_000_000;
    let template = current.build_template(successor).unwrap();
    current.prepare_snapshot_job(&template).unwrap();
    fs::remove_dir_all(&path).unwrap();
}

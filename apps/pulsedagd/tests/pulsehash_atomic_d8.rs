#![cfg(feature = "pulsehash-study")]
//! Test-only race in a disposable DB. No node routes or accepted namespaces.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{self, Command},
    sync::{Barrier, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use pulsedag_core::{
    block_envelope_v3::{BlockEnvelopeV3, DormantNativeHybridBodyBudgetV3},
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    header_v3::BlockHeaderV3,
    hybrid_authorization::{sign_hybrid, HybridAuthSignature},
    ml_dsa_65,
    native_gd08_hybrid_ordinary_trial_v3::{
        pulsehash::inspect_pulsehash_d8_from_genesis, DormantGd08OrdinaryHypothesisV3,
    },
    pow_v3::pulsehash_cpu_study::CpuProfile,
    pulsehash_startup_study::{AuthenticatedD8Startup, D8StartupPin},
    ChainBindingV3,
};
use pulsedag_rpc::pulsehash_d8_study::{
    PulseHashD8NonceSubmission, PulseHashD8RpcHistory, PulseHashD8SnapshotJob,
};
use pulsedag_storage::PulseHashHybridEnvelopeFrame as Frame;
use rocksdb::{IteratorMode, Options, WriteBatch, WriteOptions, DB};
use serde::Deserialize;
use serde_json::{json, Value};

const HISTORY: &str = "pulsehash-study-history-v1";
const BUDGET: DormantNativeHybridBodyBudgetV3 =
    DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS;
type Rows = BTreeMap<String, Vec<u8>>;

#[path = "pulsehash_atomic_d8/legacy_boundaries.rs"]
mod legacy_boundaries;
#[path = "pulsehash_atomic_d8/loopback.rs"]
mod loopback;
#[path = "pulsehash_atomic_d8/maturity.rs"]
mod maturity;

#[derive(Clone, Deserialize)]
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    Never,
    BeforeBatch,
    AfterSync,
}

fn sync(db: &DB, rows: &Rows, stop: Stop) {
    let mut batch = WriteBatch::default();
    for (key, value) in rows {
        batch.put(key.as_bytes(), value);
    }
    let mut options = WriteOptions::default();
    options.set_sync(true);
    if stop == Stop::BeforeBatch {
        process::exit(86);
    }
    db.write_opt(batch, &options).unwrap();
    if stop == Stop::AfterSync {
        process::exit(87);
    }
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

// The independent atomic corpus uses the matrix/Q64/D=8 configuration from
// scripts/pulsehash_d8_atomic.py. Its dedicated chain ID is NOT public identity.
// The signing seeds below are test-only, never node configuration.
struct FixtureIdentity {
    pin: D8StartupPin,
    pq_public: Vec<u8>,
    signature: HybridAuthSignature,
}

impl FixtureIdentity {
    fn new(fixture: &Fixture) -> Self {
        Self::from_binding(
            ChainBindingV3::new(&fixture.chain, bytes32(&fixture.root)).unwrap(),
            bytes32("ed583aabc6abe2e41fb0360f23ef87b8c56d772f178e9594db1c7942b852ef0c"),
            fixture.genesis.timestamp_ns,
        )
    }

    fn from_binding(
        binding: ChainBindingV3,
        config_digest: [u8; 32],
        genesis_timestamp_ns: u64,
    ) -> Self {
        // Only the settlement chain counts blue blocks.
        let work = if binding.chain_id() == pulsedag_core::pow_v3::K32_SETTLEMENT_CHAIN {
            "bae71ee5ef63b7321725a516a1fbe81dc095787b2676572e2995d34fe9dae37c"
        } else {
            "aefa0aba21c331ddaa00269f771c4de68d7a646a5543f069f641a5785101eab6"
        };
        let pin = D8StartupPin::new(
            binding,
            bytes32("70347c83b67766b02625b5d289c86b4b654600e40d6f2d925cc3f94eab150783"),
            bytes32(work),
            config_digest,
            genesis_timestamp_ns,
        )
        .unwrap();
        let (pq_public, secret) = ml_dsa_65::keygen_from_seed(&[89; 32]);
        let signature = sign_hybrid(&[73; 32], &secret, pin.payload()).unwrap();
        Self {
            pin,
            pq_public: pq_public.to_vec(),
            signature,
        }
    }

    fn authenticated(&self) -> AuthenticatedD8Startup<'_> {
        let ed = bytes32("772c8a442b7db06e166cfbc1ccbcbcde6f3eba76a4e98ef3ffc519502237d6ef");
        self.pin
            .authenticate(self.pin.payload(), &ed, &self.pq_public, &self.signature)
            .unwrap()
    }
}

// A single-generation fixture. The only possible inputs are the two
// independently pinned solutions. A submitter cannot supply a row map.
struct Writer {
    db: DB,
    fixture: Fixture,
    identity: FixtureIdentity,
    base: Rows,
    history: PulseHashD8RpcHistory,
    job: PulseHashD8SnapshotJob,
    published: Mutex<Option<Rows>>,
}

impl Writer {
    fn seed(fixture: &Fixture, path: &Path) -> Self {
        fs::create_dir(path).unwrap();
        let base = fixture.image(&fixture.base, 0);
        let mut options = Options::default();
        options.create_if_missing(true);
        sync(&DB::open(&options, path).unwrap(), &base, Stop::Never);
        let history = fixture.pinned(path, 0);
        let identity = FixtureIdentity::new(fixture);
        let authenticated = identity.authenticated();
        let proposed = fixture.successors[0].header.clone();
        let reference_ns = proposed.timestamp_ns;
        let job = history
            .prepare_authenticated_snapshot_job(&authenticated, proposed, reference_ns)
            .unwrap();
        for block in &fixture.successors {
            let input = PulseHashD8NonceSubmission {
                job_id: job.id().to_owned(),
                nonce: block.header.nonce,
            };
            assert_eq!(
                history
                    .resolve_authenticated_snapshot_nonce(
                        &authenticated,
                        &job,
                        &input,
                        reference_ns,
                    )
                    .unwrap(),
                Some(block.header.clone())
            );
        }
        Self {
            db: DB::open(&Options::default(), path).unwrap(),
            fixture: fixture.clone(),
            identity,
            published: Mutex::new(Some(base.clone())),
            base,
            history,
            job,
        }
    }

    fn resolve_nonce(
        &self,
        job: &PulseHashD8SnapshotJob,
        input: &PulseHashD8NonceSubmission,
    ) -> Result<Option<BlockHeaderV3>, String> {
        // Logical time comes from the fixed local job, never the miner.
        self.history.resolve_authenticated_snapshot_nonce(
            &self.identity.authenticated(),
            job,
            input,
            job.template().timestamp_ns,
        )
    }

    fn commit(&self, index: usize, stop: Stop) -> bool {
        let block = &self.fixture.successors[index - 1];
        let next = self.fixture.extend(&self.base, index);
        // Keep the entire base comparison, retained-job check, sync write
        // and publication under the mutex. A panic poisons the writer.
        let mut published = self.published.lock().unwrap();
        if published.as_ref() != Some(&self.base) || scan(&self.db) != self.base {
            return false;
        }
        let input = PulseHashD8NonceSubmission {
            job_id: self.job.id().to_owned(),
            nonce: block.header.nonce,
        };
        if block.chain_id != self.fixture.chain
            || self.resolve_nonce(&self.job, &input).unwrap().as_ref() != Some(&block.header)
        {
            return false;
        }
        *published = None;
        sync(&self.db, &next, stop);
        *published = Some(next);
        true
    }
}

fn fixture() -> Fixture {
    serde_json::from_str(include_str!(
        "../../../docs/fixtures/pulsehash_v1_1_atomic_d8.json"
    ))
    .unwrap()
}

fn fresh_path(label: &str) -> PathBuf {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    std::env::temp_dir().join(format!(
        "pulsehash-d8-{label}-{}-{}",
        process::id(),
        now.as_nanos()
    ))
}

// Reopen read/write so RocksDB can recover the WAL after process exit.
// Check *all* rows, including the absence of records from excluded solutions.
fn audit(fixture: &Fixture, path: &Path, index: usize) -> Vec<BlockEnvelopeV3> {
    let db = DB::open(&Options::default(), path).unwrap();
    let recovered = scan(&db);
    let base = fixture.image(&fixture.base, 0);
    let expected = if index == 0 {
        base
    } else {
        fixture.extend(&base, index)
    };
    assert_eq!(recovered, expected);
    for (i, block) in fixture.successors.iter().enumerate() {
        if i + 1 != index {
            assert!(!recovered.keys().any(|key| key.ends_with(&block.hash)));
        }
    }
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
    let replayed = fixture.image(&blocks, index);
    for (key, value) in replayed {
        assert_eq!(recovered[&key], value);
    }
    drop(db);
    blocks
}

#[test]
fn pulsehash_d8_competing_jobs_commit_once_and_replay() {
    let fixture = fixture();
    let path = fresh_path("race");
    let writer = Writer::seed(&fixture, &path);
    // A valid solution cannot override a changed durable history under the
    // same published tip. Fail before writing anything, then repair the fixture.
    writer.db.put(HISTORY, b"substitution").unwrap();
    let altered = scan(&writer.db);
    assert!(!writer.commit(1, Stop::Never));
    assert_eq!(scan(&writer.db), altered);
    writer.db.put(HISTORY, &writer.base[HISTORY]).unwrap();
    let ready = Barrier::new(2);
    let race = |index| {
        ready.wait();
        writer.commit(index, Stop::Never)
    };
    let (a, b) = std::thread::scope(|scope| {
        let first = scope.spawn(|| race(1));
        let second = race(2);
        (first.join().unwrap(), second)
    });
    assert_ne!(a, b);
    let winner = if a { 1 } else { 2 };
    let expected = fixture.extend(&writer.base, winner);
    assert_eq!(writer.published.lock().unwrap().as_ref(), Some(&expected));
    let job = writer.job;
    drop(writer.db);
    let blocks = audit(&fixture, &path, winner);
    let current = fixture.pinned(&path, winner);
    let startup = writer.identity.authenticated();
    for block in &fixture.successors {
        let input = PulseHashD8NonceSubmission {
            job_id: job.id().to_owned(),
            nonce: block.header.nonce,
        };
        assert!(current
            .resolve_authenticated_snapshot_nonce(&startup, &job, &input, block.header.timestamp_ns)
            .unwrap()
            .is_none());
    }
    let mut successor = blocks.last().unwrap().header.clone();
    successor.parents = vec![blocks.last().unwrap().hash.clone()];
    successor.height += 1;
    successor.timestamp_ns += 500_000_000;
    let reference_ns = successor.timestamp_ns;
    current
        .prepare_authenticated_snapshot_job(&startup, successor, reference_ns)
        .unwrap();
    fs::remove_dir_all(&path).unwrap();
}

const CHILD_STAGE: &str = "PULSEDAG_D8_ATOMIC_CHILD_STAGE";

// Only the parent passes a stage. The child creates a new database in the
// parent's disposable working directory and never accepts a database path.
#[test]
#[ignore = "launched by pulsehash_d8_recovery_across_sync"]
fn pulsehash_d8_exit_child() {
    let Ok(stage) = std::env::var(CHILD_STAGE) else {
        return;
    };
    let stop = match stage.as_str() {
        "before" => Stop::BeforeBatch,
        "after" => Stop::AfterSync,
        _ => panic!("unexpected child stage"),
    };
    let fixture = fixture();
    let writer = Writer::seed(&fixture, Path::new("store"));
    writer.commit(1, stop);
    panic!("child returned from commit");
}

#[test]
fn pulsehash_d8_recovery_across_sync() {
    let fixture = fixture();
    for (stage, code, index) in [("before", 86, 0), ("after", 87, 1)] {
        let dir = fresh_path(stage);
        fs::create_dir(&dir).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "pulsehash_d8_exit_child"])
            .env(CHILD_STAGE, stage)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        let path = dir.join("store");
        audit(&fixture, &path, index);
        let history = fixture.pinned(&path, index);
        let next = &fixture.successors[0].header;
        let identity = FixtureIdentity::new(&fixture);
        let startup = identity.authenticated();
        let draft =
            history.prepare_authenticated_snapshot_job(&startup, next.clone(), next.timestamp_ns);
        if index == 0 {
            let job = draft.unwrap();
            let input = PulseHashD8NonceSubmission {
                job_id: job.id().to_owned(),
                nonce: next.nonce,
            };
            assert_eq!(
                history
                    .resolve_authenticated_snapshot_nonce(&startup, &job, &input, next.timestamp_ns)
                    .unwrap(),
                Some(next.clone())
            );
        } else {
            assert!(draft.is_err());
        }
        fs::remove_dir_all(dir).unwrap();
    }
}

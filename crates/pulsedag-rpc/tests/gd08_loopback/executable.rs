//! Exercise the separately built CLI with a real router and disposable journal.
use std::{fs, path::Path, process::Output};

use pulsedag_core::{
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    hybrid_authorization::sign_hybrid,
    ml_dsa_65,
    pow_v3::{pulsehash_cpu_study::CpuProfile, K32_SETTLEMENT_CHAIN},
    pqc::{encode_hybrid_public_key_v1, encode_hybrid_signature_v1},
    pulsehash_startup_study::D8StartupPin,
    ChainBindingV3,
};
use serde_json::{json, Value};

use super::{
    authenticate, gd08_support::Fixture, open, Arc, AtomicU64, Gd08JournalV3, Host, Mutex, Node,
    PATIENCE, START, STEP,
};

const SPEC: &str = "70347c83b67766b02625b5d289c86b4b654600e40d6f2d925cc3f94eab150783";
const WORK: &str = "bae71ee5ef63b7321725a516a1fbe81dc095787b2676572e2995d34fe9dae37c";

fn documents(dir: &Path) -> Fixture {
    let study: Value = serde_json::from_str(include_str!(
        "../../../../docs/fixtures/pulsehash_v1_1_k32_settlement.json"
    ))
    .unwrap();
    let chain = study["chain"].as_str().unwrap();
    assert_eq!(chain, K32_SETTLEMENT_CHAIN);
    let digest = |hex: &str| hex::decode(hex).unwrap().try_into().unwrap();
    let genesis = dormant_native_genesis_envelope_v3_ns(chain, START).unwrap();
    assert_eq!(genesis.hash, study["genesis"].as_str().unwrap());
    let binding = ChainBindingV3::new(chain, digest(&genesis.hash)).unwrap();
    let pin = D8StartupPin::new(
        binding,
        digest(SPEC),
        digest(WORK),
        digest(study["config"].as_str().unwrap()),
        START,
    )
    .unwrap();
    // Public test seeds, matching gd08_support::authenticate.
    let seed = [73; 32];
    let ed = ed25519_dalek::SigningKey::from_bytes(&seed)
        .verifying_key()
        .to_bytes();
    let (pq, secret) = ml_dsa_65::keygen_from_seed(&[89; 32]);
    let local = json!({
        "chain_id": chain, "genesis": genesis.hash, "genesis_timestamp_ns": START,
        "algorithm_digest": SPEC, "work_rule_digest": WORK, "config_digest": study["config"],
        "authority": encode_hybrid_public_key_v1(&ed, &pq).unwrap(),
    });
    fs::write(dir.join("pin.json"), local.to_string()).unwrap();
    let original = sign_hybrid(&seed, &secret, pin.payload()).unwrap();
    for file in ["signed.json", "bad-ed.json", "bad-pq.json"] {
        let mut sig = original.clone();
        match file {
            "bad-ed.json" => sig.ed25519[0] ^= 1,
            "bad-pq.json" => sig.ml_dsa_65[0] ^= 1,
            _ => {}
        }
        let signed = json!({
            "payload": hex::encode(pin.payload()),
            "signature": encode_hybrid_signature_v1(&sig.ed25519, &sig.ml_dsa_65).unwrap(),
        });
        fs::write(dir.join(file), signed.to_string()).unwrap();
    }
    // A correctly signed D8 identity under the same test keys must still
    // fail the CLI's allowlist before it requests any work.
    let other = super::gd08_support::fixture();
    let mut foreign = local;
    foreign["chain_id"] = json!(other.genesis.chain_id);
    foreign["genesis"] = json!(other.genesis.hash);
    foreign["config_digest"] = json!(hex::encode([3u8; 32]));
    let payload = other.pin.payload();
    let sig = sign_hybrid(&seed, &secret, payload).unwrap();
    assert!(other.pin.authenticate(payload, &ed, &pq, &sig).is_some());
    let signed = json!({
        "payload": hex::encode(payload),
        "signature": encode_hybrid_signature_v1(&sig.ed25519, &sig.ml_dsa_65).unwrap(),
    });
    let alt = dir.join("other");
    fs::create_dir(&alt).unwrap();
    fs::write(alt.join("pin.json"), foreign.to_string()).unwrap();
    fs::write(alt.join("signed.json"), signed.to_string()).unwrap();
    Fixture {
        genesis,
        pin,
        profile: CpuProfile::new(chain).unwrap(),
    }
}

async fn invoke(dir: &Path, profile: &str, address: &str) -> Output {
    let binary = std::env::var_os("PULSEDAG_GD08_TEST_MINER").unwrap();
    let mut command = tokio::process::Command::new(binary);
    command.kill_on_drop(true).current_dir(dir).args([
        "--gd08-study",
        "pin.json",
        profile,
        address,
        "1",
        "3",
    ]);
    tokio::time::timeout(PATIENCE, command.output())
        .await
        .expect("miner stalled")
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "CI supplies the separately built pulsedag-miner binary"]
async fn signed_cli_mines_one_durable_block() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let fixture: &'static _ = Box::leak(Box::new(documents(dir)));
    let startup: &'static _ = Box::leak(Box::new(authenticate(&fixture.pin)));
    let path = dir.join("journal");
    let host = Arc::new(Host {
        binding: startup.binding(),
        clock: AtomicU64::new(START + STEP),
        published: Mutex::new(Vec::new()),
    });
    let journal =
        Gd08JournalV3::create(&path, startup, &fixture.profile, &fixture.genesis).unwrap();
    let node = Node::start(journal, &fixture.profile, &host, "127.0.0.1:0").await;
    let address = node.address.to_string();
    let wrong_pin = "failed D=8 startup authentication";
    let remote = "requires a loopback address";
    for (profile, endpoint, expected) in [
        ("bad-ed.json", address.as_str(), wrong_pin),
        ("bad-pq.json", address.as_str(), wrong_pin),
        ("signed.json", "192.0.2.1:8000", remote),
    ] {
        let output = invoke(dir, profile, endpoint).await;
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains(expected));
        assert!(output.stdout.is_empty());
    }
    let output = invoke(&dir.join("other"), "signed.json", &address).await;
    assert!(!output.status.success());
    let reason = "GD-08 is restricted to the K=32 settlement study";
    assert!(String::from_utf8_lossy(&output.stderr).contains(reason));
    assert!(output.stdout.is_empty());
    assert_eq!(node.rpc.journal().base().unwrap().generation, 0);
    let now = host.clock.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(now, START + STEP);

    let output = invoke(dir, "signed.json", &address).await;
    assert!(output.status.success(), "{output:?}");
    let last = node.stop().await;
    assert_eq!(last.generation, 1);
    let published = host.published.lock().unwrap();
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].header.nonce % 3, 1);
    assert_eq!(last.tip, published[0].hash);
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        format!("GD08_STUDY_RECEIPT {}", last.tip)
    );
    assert_eq!(open(&path, startup, fixture).base().unwrap(), last);
}

/// Give the process test a real journal one position before maturity. Only the
/// first reward goes to the payer. Later rewards must not mask a wrong change.
#[test]
#[ignore = "scripts/test_gd08_processes.py supplies two addresses and a fresh directory"]
fn prepare_wallet_history() {
    use super::gd08_support::claim_to;
    use pulsedag_rpc::pulsehash_d8_study::{Gd08WorkRpc, PulseHashD8NonceSubmission};

    let dir = std::path::PathBuf::from(std::env::var_os("GD08_TEST_HOME").unwrap());
    assert!(dir.is_absolute());
    fs::create_dir(&dir).unwrap();
    let payer = std::env::var("GD08_TEST_PAYER").unwrap();
    let later = std::env::var("GD08_TEST_LATER").unwrap();
    assert_ne!(payer, later);
    let fixture = documents(&dir);
    let startup = authenticate(&fixture.pin);
    let binding = startup.binding();
    let path = dir.join("history");
    let journal =
        Gd08JournalV3::create(&path, &startup, &fixture.profile, &fixture.genesis).unwrap();
    let rpc = Gd08WorkRpc::new(journal, &fixture.profile).unwrap();
    for position in 1_u64..=7_200 {
        let address = if position == 1 { &payer } else { &later };
        let now = START + STEP * position;
        let claim = |height| claim_to(binding, address, height);
        let work = rpc.work(now, claim).unwrap();
        let job = fixture
            .profile
            .prepare(&work.header, work.header.difficulty)
            .unwrap();
        let nonce = (0..u64::MAX)
            .find(|nonce| job.meets_target(*nonce))
            .unwrap();
        let solution = PulseHashD8NonceSubmission {
            job_id: work.job_id,
            nonce,
        };
        let accepted = rpc.submit(&solution).unwrap();
        assert!(!accepted.repeated);
        assert_eq!(accepted.block.header.height, position);
    }
    let base = rpc.journal().base().unwrap();
    assert_eq!(base.generation, 7_200);
    assert_eq!(base.totals.score, 7_200);
    assert_eq!(base.totals.balance, 0);
    assert_eq!(base.totals.issued, base.totals.reserved);
    fs::write(dir.join("tip.txt"), base.tip).unwrap();
}

/// A history with many small coins, and one signed spend of each, for the load of
/// scripts/gd08_delay.py. Every spend is written as its length in four bytes, little
/// endian, and its canonical bytes.
#[test]
#[ignore = "scripts/gd08_delay.py explains how to run it"]
fn prepare_delay_load() {
    use super::gd08_support::Owner;
    use pulsedag_core::{tx_v3_bin::decode_transaction_v3_bin, types::Transaction, types::Utxo};

    /// The most outputs of one spend.
    const PARTS: u64 = 256;
    /// Spends of that size that fit in one block.
    const SPLITS: usize = 3;
    let spends: u64 = std::env::var("GD08_TEST_SPENDS").unwrap().parse().unwrap();
    let splits = spends.div_ceil(PARTS);
    let dir = std::path::PathBuf::from(std::env::var_os("GD08_TEST_HOME").unwrap());
    assert!(dir.is_absolute());
    fs::create_dir(&dir).unwrap();
    let fixture = documents(&dir);
    let startup = authenticate(&fixture.pin);
    let binding = startup.binding();
    let journal = Gd08JournalV3::create(
        &dir.join("history"),
        &startup,
        &fixture.profile,
        &fixture.genesis,
    )
    .unwrap();
    let owner = Owner::new(5);
    let mut now = START;
    let mut mine = |spends: &[Transaction]| {
        now += STEP;
        let (base, plan) = journal.mining_parents(now).unwrap();
        let claim = owner.claim(plan.height, binding).unwrap();
        let mut block = journal
            .compose(&base, plan.parents, plan.timestamp_ns, claim, spends)
            .unwrap();
        assert_eq!(block.transactions.len(), 1 + spends.len());
        let bits = block.header.difficulty;
        let job = fixture.profile.prepare(&block.header, bits).unwrap();
        block.header.nonce = (0..u64::MAX)
            .find(|nonce| job.meets_target(*nonce))
            .unwrap();
        let proof = fixture.profile.evaluate_header(&block.header, bits);
        block.hash = proof.unwrap().block_hash;
        journal.accept(&block).unwrap();
    };
    let coins = |coinbase| -> Vec<Utxo> {
        journal
            .read_ledger(|_, ledger| {
                let coins = ledger.live().values();
                coins
                    .filter(|coin| coin.coinbase == coinbase)
                    .cloned()
                    .collect()
            })
            .unwrap()
    };
    for _ in 0..7_200 + splits {
        mine(&[]);
    }
    let rewards = coins(true);
    assert_eq!(rewards.len() as u64, splits);
    for coins in rewards.chunks(SPLITS) {
        let spends = coins.iter().map(|coin| {
            let (txid, wire) = owner.split(coin, PARTS, 1_000, 1, binding);
            let mut spend = decode_transaction_v3_bin(&wire).unwrap();
            spend.txid = txid;
            spend
        });
        mine(&spends.collect::<Vec<_>>());
    }
    let mut small = coins(false);
    assert_eq!(small.len() as u64, splits * PARTS);
    small.truncate(spends as usize);
    let threads = std::thread::available_parallelism().unwrap().get();
    let signed: Vec<Vec<u8>> = std::thread::scope(|scope| {
        let parts: Vec<_> = small
            .chunks(small.len().div_ceil(threads))
            .map(|part| {
                let owner = &owner;
                scope.spawn(move || {
                    let mut bytes = Vec::new();
                    for coin in part {
                        let (_, wire) = owner.pay(coin, 1_000, 1, binding);
                        bytes.extend((wire.len() as u32).to_le_bytes());
                        bytes.extend(wire);
                    }
                    bytes
                })
            })
            .collect();
        parts.into_iter().map(|part| part.join().unwrap()).collect()
    });
    fs::write(dir.join("spends.bin"), signed.concat()).unwrap();
}

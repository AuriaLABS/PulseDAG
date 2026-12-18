use super::*;
use pulsedag_core::{
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    native_gd08_hybrid_ordinary_trial_v3::{
        pulsehash::start_first_maturity_study, DormantGd08OrdinaryHypothesisV3,
    },
    ChainBindingV3,
};
use serde_json::Value;
use std::{cell::Cell, process::Command, thread};

pub(super) const BEFORE_BATCH: i32 = 86;
pub(super) const AFTER_SYNC: i32 = 87;
const CHILD_STAGE: &str = "PULSEDAG_MATURITY_CHILD_STAGE";
const CHILD_INDEX: &str = "PULSEDAG_MATURITY_CHILD_INDEX";
const TEST: &str =
    "pulsehash_history_disk::maturity::tests::first_mature_spend_survives_atomic_reopen";

thread_local! {
    static STOP: Cell<i32> = const { Cell::new(0) };
}

pub(super) fn stop_if_armed(stage: i32) {
    if STOP.get() == stage {
        std::process::exit(stage);
    }
}

fn interrupt(index: usize, stage: i32) {
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", TEST])
        .env(CHILD_INDEX, index.to_string())
        .env(CHILD_STAGE, stage.to_string())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(stage));
}

#[test]
#[ignore = "requires the Python D=8 maturity exchange"]
fn first_mature_spend_survives_atomic_reopen() {
    let source = std::env::var("PULSEDAG_MATURITY_EXCHANGE").unwrap();
    let path = Path::new(&source).with_extension("rocks");
    let bytes = fs::read(&source).unwrap();
    let blocks: Vec<BlockEnvelopeV3> = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(blocks.len(), 7203);
    let pins: Value = serde_json::from_str(include_str!(
        "../../../../../docs/fixtures/pulsehash_v1_1_maturity_d8.json"
    ))
    .unwrap();
    let chain = pins["chain"].as_str().unwrap();
    let ns = pins["start"].as_u64().unwrap();
    let genesis = dormant_native_genesis_envelope_v3_ns(chain, ns).unwrap();
    assert_eq!(pins["genesis"], genesis.hash);
    let hash = hex::decode(&genesis.hash).unwrap().try_into().unwrap();
    let binding = ChainBindingV3::new(chain, hash).unwrap();
    let mut fork = BTreeMap::from([(genesis.hash.clone(), genesis)]);
    for block in &blocks[..6] {
        assert!(fork.insert(block.hash.clone(), block.clone()).is_none());
    }
    let edges = &pins["eligible_only"]["edges"];
    let replay = || {
        let mut view = start_first_maturity_study(
            &binding,
            ns,
            &blocks[5].hash,
            &fork,
            DormantGd08OrdinaryHypothesisV3::EligibleOnly,
        )
        .unwrap();
        for block in &blocks[6..7201] {
            view.append(block).unwrap();
        }
        assert_eq!(edges[0]["tip"], view.boundary().tip);
        view
    };
    let suffix = &blocks[7201..];
    let interrupted = Path::new(&source).with_extension("interrupted.rocks");
    let recover = |n| PulseHashMaturityJournal::recover(&interrupted, replay(), &suffix[..n]);
    if let Ok(value) = std::env::var(CHILD_STAGE) {
        let stage: i32 = value.parse().unwrap();
        let index: usize = std::env::var(CHILD_INDEX).unwrap().parse().unwrap();
        assert!(matches!(stage, BEFORE_BATCH | AFTER_SYNC));
        assert!(index < suffix.len());
        let journal = recover(index).unwrap();
        let base = journal.boundary().unwrap();
        STOP.set(stage);
        journal.submit(&base, &suffix[index]).unwrap();
        panic!("child returned from a submission that should have terminated it");
    }

    // Abrupt exits bypass Rust destructors. Keep the parent off the DB until
    // the child is gone and require the complete old or new generation.
    drop(PulseHashMaturityJournal::create(&interrupted, replay()).unwrap());
    for (index, block) in suffix.iter().enumerate() {
        let mut previous = None;
        for stage in [BEFORE_BATCH, AFTER_SYNC] {
            interrupt(index, stage);
            let count = index + usize::from(stage == AFTER_SYNC);
            let other = if count == index { index + 1 } else { index };
            assert!(recover(other).is_err());
            let journal = recover(count).unwrap();
            let edge = journal.boundary().unwrap();
            assert_eq!(edges[count]["tip"], edge.tip);
            assert_eq!(edges[count]["root"], edge.root);
            assert_eq!(edge.balance + edge.reserved, edge.issued);
            assert_eq!(edge.fees, u64::from(count == 2));
            if stage == BEFORE_BATCH {
                previous = Some(edge);
            } else {
                let retry = journal.submit(previous.as_ref().unwrap(), block);
                assert!(retry.unwrap_err().contains("stale"));
                assert_eq!(journal.boundary().unwrap(), edge);
            }
        }
    }
    fs::remove_dir_all(&interrupted).unwrap();

    let opening = replay();
    let base = opening.boundary().clone();
    let journal = PulseHashMaturityJournal::create(&path, opening).unwrap();
    let first = journal.submit(&base, &suffix[0]).unwrap();
    assert_eq!(edges[1]["tip"], first.tip);
    assert_eq!(first.balance, 366_296_897);
    assert!(journal.submit(&base, &suffix[1]).is_err());
    let mut forged = suffix[1].clone();
    forged.transactions[1].fee += 1;
    assert!(journal.submit(&first, &forged).is_err());
    assert_eq!(journal.boundary().unwrap(), first);
    let receipt = thread::scope(|scope| {
        let a = scope.spawn(|| journal.submit(&first, &suffix[1]));
        let b = scope.spawn(|| journal.submit(&first, &suffix[1]));
        match (a.join().unwrap(), b.join().unwrap()) {
            (Ok(edge), Err(error)) | (Err(error), Ok(edge)) => {
                assert!(error.contains("stale"));
                edge
            }
            other => panic!("expected exactly one receipt, got {other:?}"),
        }
    });
    assert_eq!(edges[2]["tip"], receipt.tip);
    assert_eq!(edges[2]["root"], receipt.root);
    assert_eq!(receipt.balance, 732_593_793);
    assert_eq!(receipt.fees, 1);
    assert_eq!(receipt.reserved, 2_637_337_660_650);
    assert_eq!(receipt.balance + receipt.reserved, receipt.issued);
    drop(journal);

    assert!(PulseHashMaturityJournal::recover(&path, replay(), &suffix[..1]).is_err());
    let journal = PulseHashMaturityJournal::recover(&path, replay(), suffix).unwrap();
    {
        let locked = journal.state.lock().unwrap();
        let recovered = &locked.as_ref().unwrap().view;
        assert_eq!(recovered.boundary(), &receipt);
        assert_eq!(recovered.coins().len(), 2);
    }
    journal.db.delete("journal/7201").unwrap();
    assert!(journal.submit(&receipt, &suffix[1]).is_err());
    assert!(journal.boundary().is_err());
    drop(journal);
    assert!(PulseHashMaturityJournal::recover(&path, replay(), suffix).is_err());
    fs::remove_dir_all(&path).unwrap();

    check_terminal_switches(
        &path,
        suffix,
        &edges[2],
        || PulseHashMaturityJournal::create(&path, replay()).unwrap(),
        |history| PulseHashMaturityJournal::recover(&path, replay(), history),
    );
}

fn check_terminal_switches<'a>(
    path: &Path,
    suffix: &[BlockEnvelopeV3],
    spend: &Value,
    create: impl Fn() -> PulseHashMaturityJournal<'a>,
    recover: impl Fn(&[BlockEnvelopeV3]) -> Result<PulseHashMaturityJournal<'a>, String>,
) {
    let pins: Value = serde_json::from_str(include_str!(
        "../../../../../docs/fixtures/pulsehash_v1_1_maturity_siblings_d8.json"
    ))
    .unwrap();
    let release = &suffix[0];
    let signed = &suffix[1];
    assert_eq!(pins["parent"], release.hash);
    assert_eq!(pins["signed"], signed.hash);
    let sibling = |name: &str| {
        let mut block = signed.clone();
        block.transactions.truncate(1);
        block.header.merkle_root = pins["merkle_root"].as_str().unwrap().into();
        block.header.state_root = pins[name]["state_root"].as_str().unwrap().into();
        block.header.nonce = pins[name]["nonce"].as_u64().unwrap();
        block.hash = pins[name]["hash"].as_str().unwrap().into();
        block
    };
    let lower = sibling("lower");
    let higher = sibling("higher");
    let wrong = sibling("wrong_root");
    assert!(wrong.hash < lower.hash && lower.hash < signed.hash && signed.hash < higher.hash);

    // The same parent can either restore the spent coin or spend it. Neither
    // the displaced fee nor an output from the old branch may carry over.
    for (old, winner, expected) in [(signed, &lower, &pins), (&higher, signed, spend)] {
        let journal = create();
        let opening = journal.boundary().unwrap();
        let first = journal.submit(&opening, release).unwrap();
        assert!(journal.replace_terminal(&first, winner).is_err());
        let prior = journal.submit(&first, old).unwrap();
        drop(journal);
        let history = [release.clone(), old.clone(), winner.clone()];
        let journal = recover(&history[..2]).unwrap();
        let reject = |block| journal.replace_terminal(&prior, block).unwrap_err();
        assert!(reject(&wrong).contains("root mismatch"));
        assert!(reject(&higher).contains("does not win"));
        assert!(reject(release).contains("direct selected child"));
        assert!(journal.submit(&prior, winner).is_err());
        assert_eq!(journal.boundary().unwrap(), prior);
        let receipt = thread::scope(|scope| {
            let a = scope.spawn(|| journal.replace_terminal(&prior, winner));
            let b = scope.spawn(|| journal.replace_terminal(&prior, winner));
            match (a.join().unwrap(), b.join().unwrap()) {
                (Ok(edge), Err(error)) | (Err(error), Ok(edge)) => {
                    assert!(error.contains("stale"));
                    edge
                }
                other => panic!("expected exactly one branch switch, got {other:?}"),
            }
        });
        assert_eq!(receipt.tip, winner.hash);
        assert_eq!(receipt.root, winner.header.state_root);
        assert_ne!(receipt.root, prior.root);
        assert_eq!(receipt.score, prior.score);
        assert_eq!(receipt.issued, prior.issued);
        assert_eq!(receipt.balance, expected["balance"]);
        assert_eq!(receipt.fees, expected["fees"]);
        assert_eq!(receipt.reserved, expected["reserved"]);
        assert_eq!(receipt.balance + receipt.reserved, receipt.issued);
        drop(journal);

        assert!(recover(&history[..2]).is_err());
        assert!(recover(&[release.clone(), winner.clone()]).is_err());
        if old.hash == signed.hash {
            // Same generation, winning tip and UTXOs, different displaced ID.
            let substituted = [release.clone(), higher.clone(), winner.clone()];
            assert!(matches!(recover(&substituted), Err(e) if e.contains("differs from replay")));
        }
        let journal = recover(&history).unwrap();
        assert_eq!(journal.boundary().unwrap(), receipt);
        assert!(journal.replace_terminal(&receipt, &lower).is_err());
        let db = &journal.db;
        let head: Value = serde_json::from_slice(&db.get("head").unwrap().unwrap()).unwrap();
        assert_eq!(head["generation"], 4);
        assert_eq!(head["tip"], winner.hash);
        assert_eq!(db.get("displaced").unwrap().unwrap(), old.hash.as_bytes());
        for prefix in ["member", "body"] {
            assert!(db.get(format!("{prefix}/{}", old.hash)).unwrap().is_none());
            assert!(db
                .get(format!("{prefix}/{}", winner.hash))
                .unwrap()
                .is_some());
        }
        let coins = head["coins"].as_array().unwrap();
        let tx = &signed.transactions[1];
        let original = &tx.inputs[0].previous_output.txid;
        let has = |id: &str| coins.iter().any(|c| c["outpoint"]["txid"] == id);
        assert_eq!(coins.len(), 2);
        assert_eq!(has(original), winner.hash != signed.hash);
        assert_eq!(has(&tx.txid), winner.hash == signed.hash);
        db.put(format!("member/{}", old.hash), [1]).unwrap();
        drop(journal);
        assert!(recover(&history).is_err());
        fs::remove_dir_all(path).unwrap();
    }
}

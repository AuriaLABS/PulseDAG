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
}

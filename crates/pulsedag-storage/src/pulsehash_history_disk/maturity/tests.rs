use super::*;
use pulsedag_core::{
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    native_gd08_hybrid_ordinary_trial_v3::{
        pulsehash::start_first_maturity_study, DormantGd08OrdinaryHypothesisV3,
    },
    ChainBindingV3,
};
use serde_json::Value;
use std::thread;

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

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

fn k32_restore_frames(blocks: &mut [BlockEnvelopeV3], binding: &ChainBindingV3, ns: u64) {
    use crate::{
        NativeV3EnvelopeRestoreRecordV1, NativeV3HeaderRestoreRecordV2,
        PulseHashHybridEnvelopeFrame as Frame,
    };
    use pulsedag_core::{
        block_envelope_v3::DormantNativeHybridBodyBudgetV3, header_v3::compute_block_hash_v3,
        pow_v3::pulsehash_cpu_study::CpuProfile,
    };

    // Local target for the fixed 500 ms transcript only. Replay below
    // independently derives and checks the target from selected history.
    let bits = 0x207f_ffff;
    let budget = DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS;
    let chain = binding.chain_id();
    let profile = CpuProfile::new(chain).unwrap();
    let genesis = hex::encode(binding.genesis_hash());
    let decode = |bytes: &[u8]| Frame::decode_verified(bytes, &profile, binding, bits, budget);
    for block in blocks.iter_mut() {
        let bytes = Frame::encode_verified(block, &profile, binding, bits, budget).unwrap();
        let recovered = decode(&bytes).unwrap();
        assert_eq!(
            serde_json::to_vec(block).unwrap(),
            serde_json::to_vec(recovered.envelope()).unwrap()
        );
        *block = recovered.envelope().clone();
    }

    // A rehashed old-only block still matches its body and header commitments.
    // Refuse it both on frame import and in the historical restore APIs.
    for (block, nonce) in blocks[7205..].iter().zip([3, 5]) {
        let bytes = Frame::encode_verified(block, &profile, binding, bits, budget).unwrap();
        let mut frame: Value = serde_json::from_slice(&bytes).unwrap();
        let mut old = block.clone();
        old.header.nonce = nonce;
        old.hash = compute_block_hash_v3(&old.header, chain).unwrap();
        frame["envelope"] = serde_json::to_value(&old).unwrap();
        assert!(decode(&serde_json::to_vec(&frame).unwrap())
            .unwrap_err()
            .to_string()
            .contains("exceeds the selected-parent target"));
        assert!(NativeV3HeaderRestoreRecordV2::from_verified_header(
            chain,
            old.header.clone(),
            ns,
            &genesis
        )
        .unwrap_err()
        .to_string()
        .contains("legacy v3 proof forbidden"));
        assert!(
            NativeV3EnvelopeRestoreRecordV1::from_verified_envelope(old, chain, ns, &genesis)
                .is_err()
        );
    }
}

#[test]
#[ignore = "requires the Python K=32 settlement exchange"]
fn k32_settlement_survives_atomic_reopen() {
    let source = std::env::var("PULSEDAG_K32_EXCHANGE").unwrap();
    let path = Path::new(&source).with_extension("rocks");
    let mut blocks: Vec<BlockEnvelopeV3> =
        serde_json::from_slice(&fs::read(&source).unwrap()).unwrap();
    assert_eq!(blocks.len(), 7207);
    let pins: Value = serde_json::from_str(include_str!(
        "../../../../../docs/fixtures/pulsehash_v1_1_k32_settlement.json"
    ))
    .unwrap();
    let chain = pulsedag_core::pow_v3::K32_SETTLEMENT_CHAIN;
    let ns = pins["start"].as_u64().unwrap();
    let genesis = dormant_native_genesis_envelope_v3_ns(chain, ns).unwrap();
    assert_eq!(pins["genesis"], genesis.hash);
    let hash = hex::decode(&genesis.hash).unwrap().try_into().unwrap();
    let binding = ChainBindingV3::new(chain, hash).unwrap();
    k32_restore_frames(&mut blocks, &binding, ns);
    let mut fork = BTreeMap::from([(genesis.hash.clone(), genesis)]);
    for block in &blocks[..41] {
        assert!(fork.insert(block.hash.clone(), block.clone()).is_none());
    }
    let check = |edge: &Boundary, index: usize| {
        let expected = &pins["edges"][index];
        assert_eq!(expected["tip"], edge.tip);
        assert_eq!(expected["root"], edge.root);
        assert_eq!(expected["height"], edge.height);
        assert_eq!(expected["score"], edge.score);
        assert_eq!(expected["issued"], edge.issued);
        assert_eq!(expected["reserved"], edge.reserved);
        assert_eq!(expected["fees"], edge.fees);
        assert_eq!(expected["balance"], edge.balance);
        assert_eq!(edge.balance + edge.reserved, edge.issued);
    };
    let (prefix, suffix) = blocks.split_at(7205);
    let replay = || {
        let mut view = start_first_maturity_study(
            &binding,
            ns,
            &prefix[40].hash,
            &fork,
            DormantGd08OrdinaryHypothesisV3::EligibleOnly,
        )
        .unwrap();
        for block in &prefix[41..] {
            view.append(block).unwrap();
        }
        check(view.boundary(), 0);
        view
    };
    let journal = PulseHashMaturityJournal::create(&path, replay()).unwrap();
    let base = journal.boundary().unwrap();
    let release = journal.submit(&base, &suffix[0]).unwrap();
    check(&release, 1);
    drop(journal);

    // Rebuild the opening from genesis before authorizing the spend.
    let journal = PulseHashMaturityJournal::recover(&path, replay(), &suffix[..1]).unwrap();
    assert_eq!(journal.boundary().unwrap(), release);
    assert!(journal
        .submit(&base, &suffix[1])
        .unwrap_err()
        .contains("stale"));
    let mut forged = suffix[1].clone();
    forged.transactions[1].fee += 1;
    assert!(journal.submit(&release, &forged).is_err());
    assert_eq!(journal.boundary().unwrap(), release);
    let receipt = thread::scope(|scope| {
        let a = scope.spawn(|| journal.submit(&release, &suffix[1]));
        let b = scope.spawn(|| journal.submit(&release, &suffix[1]));
        match (a.join().unwrap(), b.join().unwrap()) {
            (Ok(edge), Err(error)) | (Err(error), Ok(edge)) => {
                assert!(error.contains("stale"));
                edge
            }
            other => panic!("expected exactly one receipt, got {other:?}"),
        }
    });
    check(&receipt, 2);
    drop(journal);

    assert!(PulseHashMaturityJournal::recover(&path, replay(), &suffix[..1]).is_err());
    let journal = PulseHashMaturityJournal::recover(&path, replay(), suffix).unwrap();
    assert_eq!(journal.boundary().unwrap(), receipt);
    assert_eq!(
        journal
            .state
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .view
            .coins()
            .len(),
        2
    );
    journal
        .db
        .delete(format!("member/{}", receipt.tip))
        .unwrap();
    drop(journal);
    assert!(PulseHashMaturityJournal::recover(&path, replay(), suffix).is_err());
    fs::remove_dir_all(&path).unwrap();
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

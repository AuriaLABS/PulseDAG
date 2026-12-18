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

// Keep the signed message and the Ed25519 component. Use the same public
// test seed as the Python exchange with a different ML-DSA signing input.
fn signed_siblings(
    signed: &BlockEnvelopeV3,
    binding: &ChainBindingV3,
) -> (BlockEnvelopeV3, BlockEnvelopeV3) {
    use pulsedag_core::{
        hybrid_authorization::HYBRID_AUTH_FIPS_CONTEXT,
        ml_dsa_65,
        pow_v3::pulsehash_cpu_study::CpuProfile,
        pqc::{decode_hybrid_signature_v1, encode_hybrid_signature_v1},
        tx_v3::{compute_txid_v3, compute_wtxid_v3, signing_message_v3},
    };
    let pins: Value = serde_json::from_str(include_str!(
        "../../../../../docs/fixtures/pulsehash_v1_1_k32_witness.json"
    ))
    .unwrap();
    let original = &signed.transactions[1];
    let message = signing_message_v3(original, binding).unwrap();
    let old = decode_hybrid_signature_v1(&original.inputs[0].signature).unwrap();
    let (_, secret) = ml_dsa_65::keygen_from_seed(&[17 ^ 0x5a; 32]);
    let pq =
        ml_dsa_65::sign_with_rnd(&secret, &[0x35; 32], &message, HYBRID_AUTH_FIPS_CONTEXT).unwrap();
    assert_ne!(old.ml_dsa_65, pq.as_slice());
    let mut sibling = signed.clone();
    let tx = &mut sibling.transactions[1];
    tx.inputs[0].signature = encode_hybrid_signature_v1(&old.ed25519, &pq).unwrap();
    assert_eq!(signing_message_v3(tx, binding).unwrap(), message);
    assert_eq!(compute_txid_v3(tx, binding).unwrap(), original.txid);
    assert_eq!(pins["txid"], original.txid);
    let witness = compute_wtxid_v3(tx, binding).unwrap();
    assert_ne!(witness, compute_wtxid_v3(original, binding).unwrap());
    assert_eq!(pins["wtxid"], witness);
    // Let admission independently recompute the Python commitment. Swapping
    // the witnesses below must fail even when the proof and txid still match.
    sibling.header.merkle_root = pins["root"].as_str().unwrap().to_owned();
    assert_ne!(sibling.header.merkle_root, signed.header.merkle_root);
    let profile = CpuProfile::new(binding.chain_id()).unwrap();
    let solve = |name: &str| {
        let mut block = sibling.clone();
        block.header.nonce = pins[name][0].as_u64().unwrap();
        let proof = profile
            .evaluate_header(&block.header, block.header.difficulty)
            .unwrap();
        assert!(proof.accepted);
        assert_eq!(pins[name][1], proof.block_hash);
        block.hash = proof.block_hash;
        block
    };
    let (lower, higher) = (solve("lower"), solve("higher"));
    assert!(lower.hash < signed.hash && signed.hash < higher.hash);
    (lower, higher)
}

fn check_witness_switch<'a>(
    path: &Path,
    binding: &ChainBindingV3,
    suffix: &[BlockEnvelopeV3],
    create: impl Fn() -> PulseHashMaturityJournal<'a>,
    recover: impl Fn(&[BlockEnvelopeV3]) -> Result<PulseHashMaturityJournal<'a>, String>,
) {
    let release = &suffix[0];
    let signed = &suffix[1];
    let (lower, higher) = signed_siblings(signed, binding);
    let head = |journal: &PulseHashMaturityJournal<'_>| -> Value {
        serde_json::from_slice(&journal.db.get("head").unwrap().unwrap()).unwrap()
    };
    for (old, winner) in [(signed, &lower), (&higher, signed)] {
        let journal = create();
        let parent = journal
            .submit(&journal.boundary().unwrap(), release)
            .unwrap();
        let prior = journal.submit(&parent, old).unwrap();
        let coins = head(&journal)["coins"].clone();
        assert_eq!(coins.as_array().unwrap().len(), 2);
        assert_eq!(prior.fees, 1);
        drop(journal);
        let history = [release.clone(), old.clone(), winner.clone()];
        let journal = recover(&history[..2]).unwrap();
        // Same txid, valid signature, valid header proof, wrong witness commitment.
        let mut mixed = winner.clone();
        mixed.transactions = old.transactions.clone();
        let error = journal.replace_terminal(&prior, &mixed).unwrap_err();
        assert!(error.contains("witness root mismatch"));
        assert_eq!(journal.boundary().unwrap(), prior);
        assert_eq!(head(&journal)["generation"], 3);
        let receipt = journal.replace_terminal(&prior, winner).unwrap();
        let mut expected = prior;
        expected.tip.clone_from(&winner.hash);
        assert_eq!(receipt, expected);
        drop(journal);
        assert!(recover(&[release.clone(), winner.clone()]).is_err());
        let journal = recover(&history).unwrap();
        assert_eq!(journal.boundary().unwrap(), expected);
        assert_eq!(head(&journal)["generation"], 4);
        assert_eq!(head(&journal)["coins"], coins);
        for prefix in ["body", "member"] {
            assert!(journal
                .db
                .get(format!("{prefix}/{}", old.hash))
                .unwrap()
                .is_none());
        }
        let key = format!("body/{}", winner.hash);
        assert_eq!(
            journal.db.get(&key).unwrap().unwrap(),
            encode(winner).unwrap()
        );
        journal.db.put(&key, encode(&mixed).unwrap()).unwrap();
        drop(journal);
        assert!(matches!(recover(&history), Err(e) if e.contains("differs from replay")));
        fs::remove_dir_all(path).unwrap();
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
    let opening = replay();
    check_witness_switch(
        &path,
        &binding,
        suffix,
        || PulseHashMaturityJournal::create(&path, opening.clone()).unwrap(),
        |history| PulseHashMaturityJournal::recover(&path, opening.clone(), history),
    );
    let journal = PulseHashMaturityJournal::create(&path, opening).unwrap();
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

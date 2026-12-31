use super::*;
use pulsedag_core::{
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    native_gd08_hybrid_ordinary_trial_v3::{
        pulsehash::start_first_maturity_study, DormantGd08OrdinaryHypothesisV3,
    },
    pulsehash_startup_study::D8StartupPin,
    ChainBindingV3,
};
use serde_json::Value;
use std::{cell::Cell, process::Command, thread};

pub(super) const BEFORE_BATCH: i32 = 86;
pub(super) const AFTER_SYNC: i32 = 87;
const CHILD_STAGE: &str = "PULSEDAG_MATURITY_CHILD_STAGE";
const CHILD_INDEX: &str = "PULSEDAG_MATURITY_CHILD_INDEX";
const CHILD_SEALED: &str = "PULSEDAG_MATURITY_CHILD_SEALED";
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
        .env_remove(CHILD_SEALED)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(stage));
}

fn sealed_pin(binding: &ChainBindingV3, ns: u64, config: [u8; 32]) -> D8StartupPin {
    use sha2::{Digest, Sha256};

    let spec = include_str!("../../../../../docs/fixtures/pulsehash_v1_1_study_spec.txt");
    let work = if binding.chain_id() == pulsedag_core::pow_v3::K32_SETTLEMENT_CHAIN {
        include_str!("../../../../../docs/fixtures/pulsehash_v1_1_work_profile_d8_blue.txt")
    } else {
        include_str!("../../../../../docs/fixtures/pulsehash_v1_1_work_profile_d8.txt")
    };
    D8StartupPin::new(
        binding.clone(),
        Sha256::digest(spec.replace("\r\n", "\n").as_bytes()).into(),
        Sha256::digest(work.replace("\r\n", "\n").as_bytes()).into(),
        config,
        ns,
    )
    .unwrap()
}

fn authenticate_pin(pin: &D8StartupPin) -> AuthenticatedD8Startup<'_> {
    use ed25519_dalek::SigningKey;
    use pulsedag_core::{hybrid_authorization::sign_hybrid, ml_dsa_65};

    let ed_seed = [73; 32];
    let ed = SigningKey::from_bytes(&ed_seed).verifying_key().to_bytes();
    let (pq, secret) = ml_dsa_65::keygen_from_seed(&[89; 32]);
    let signature = sign_hybrid(&ed_seed, &secret, pin.payload()).unwrap();
    pin.authenticate(pin.payload(), &ed, &pq, &signature)
        .unwrap()
}

fn draft(block: &BlockEnvelopeV3) -> BlockEnvelopeV3 {
    let mut template = block.clone();
    template.hash.clear();
    template.header.nonce = 0;
    template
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
    for (block, nonce) in blocks[7205..].iter().zip([1, 7]) {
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
        .contains("generic v3 proof check forbidden"));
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
        journal
            .submit(&journal.accepted_base().unwrap(), release)
            .unwrap();
        let prior = journal
            .submit(&journal.accepted_base().unwrap(), old)
            .unwrap();
        let prior_base = journal.accepted_base().unwrap();
        let coins = head(&journal)["coins"].clone();
        assert_eq!(coins.as_array().unwrap().len(), 2);
        assert_eq!(prior.fees, 1);
        drop(journal);
        let history = [release.clone(), old.clone(), winner.clone()];
        let journal = recover(&history[..2]).unwrap();
        // Same txid, valid signature, valid header proof, wrong witness commitment.
        let mut mixed = winner.clone();
        mixed.transactions = old.transactions.clone();
        let error = journal.replace_terminal(&prior_base, &mixed).unwrap_err();
        assert!(error.contains("witness root mismatch"));
        assert_eq!(journal.boundary().unwrap(), prior);
        assert_eq!(head(&journal)["generation"], 3);
        let receipt = journal.replace_terminal(&prior_base, winner).unwrap();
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
    let base = journal.accepted_base().unwrap();
    let release = journal.submit(&base, &suffix[0]).unwrap();
    check(&release, 1);
    drop(journal);

    // Rebuild the opening from genesis before authorizing the spend.
    let journal = PulseHashMaturityJournal::recover(&path, replay(), &suffix[..1]).unwrap();
    assert_eq!(journal.boundary().unwrap(), release);
    let release_base = journal.accepted_base().unwrap();
    assert!(journal
        .submit(&base, &suffix[1])
        .unwrap_err()
        .contains("stale"));
    let mut forged = suffix[1].clone();
    forged.transactions[1].fee += 1;
    assert!(journal.submit(&release_base, &forged).is_err());
    assert_eq!(journal.boundary().unwrap(), release);
    let receipt = thread::scope(|scope| {
        let a = scope.spawn(|| journal.submit(&release_base, &suffix[1]));
        let b = scope.spawn(|| journal.submit(&release_base, &suffix[1]));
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

    // Neither candidate is supplied to the writer as an expected answer.
    let opening = replay();
    let journal = PulseHashMaturityJournal::create(&path, opening.clone()).unwrap();
    let job = journal
        .build_job(
            suffix[0].header.timestamp_ns,
            suffix[0].transactions.clone(),
        )
        .unwrap();
    assert_eq!(
        job.id(),
        journal.prepare_job(&draft(&suffix[0])).unwrap().id()
    );
    assert!(journal.prepare_job(&suffix[0]).is_err());
    let base = journal.accepted_base().unwrap();
    let head = journal.db.get("head").unwrap();
    for field in 0..5 {
        let mut forged = base.clone();
        match field {
            0 => forged.commitments.generation += 1,
            1 => forged.commitments.history = "0".repeat(64),
            2 => forged.commitments.order = "0".repeat(64),
            3 => forged.commitments.chain.push_str("-foreign"),
            _ => forged.commitments.genesis = "0".repeat(64),
        }
        assert_eq!(forged.boundary(), base.boundary());
        assert_eq!(
            journal.publish_with(
                &forged,
                "stale maturity proposal".to_owned(),
                |_| panic!("stale base reached evaluator"),
                |_, _| panic!("stale base reached persistence"),
            ),
            Err("stale maturity proposal".to_owned())
        );
        assert_eq!(journal.accepted_base().unwrap(), base);
        assert_eq!(journal.db.get("head").unwrap(), head);
    }
    let mut stale_job = journal.prepare_job(&draft(&suffix[0])).unwrap();
    stale_job.base.commitments.generation += 1;
    assert_eq!(
        journal.submit_nonce(&stale_job, stale_job.id(), suffix[0].header.nonce),
        Err(PulseHashNonceError::Stale)
    );
    assert_eq!(
        journal.submit_nonce(&job, "wrong", 0),
        Err(PulseHashNonceError::Stale)
    );
    assert_eq!(
        journal.submit_nonce(&job, job.id(), 1),
        Err(PulseHashNonceError::Invalid)
    );
    assert_eq!(journal.commitments().unwrap(), opening.commitments(1));
    assert_eq!(
        journal
            .submit_nonce(&job, job.id(), suffix[0].header.nonce)
            .unwrap(),
        release
    );
    assert!(journal
        .submit_nonce(&job, job.id(), suffix[0].header.nonce)
        .is_err());

    let mut parent = opening.clone();
    parent.append(&suffix[0]).unwrap();
    let template = draft(&suffix[1]);
    assert!(journal.prepare_job(&draft(&forged)).is_err());
    let mut wrong_root = template.clone();
    wrong_root.header.state_root = "0".repeat(64);
    assert!(journal.prepare_job(&wrong_root).is_err());
    let mut wrong_generation = journal.prepare_job(&template).unwrap();
    wrong_generation.id = parent.prepare_job_id(9, &template).unwrap();
    assert_eq!(
        journal.submit_nonce(&wrong_generation, wrong_generation.id(), 0),
        Err(PulseHashNonceError::Stale)
    );
    let spend = journal.prepare_job(&template).unwrap();
    assert!(journal.submit_nonce(&spend, spend.id(), 7).is_err());
    assert_eq!(journal.commitments().unwrap(), parent.commitments(2));
    let other = (0..128)
        .filter(|nonce| *nonce != suffix[1].header.nonce)
        .find_map(|nonce| {
            let mut block = template.clone();
            block.header.nonce = nonce;
            block.hash = compute_block_hash_v3(&block.header, chain).unwrap();
            parent.clone().append(&block).ok().map(|_| block)
        })
        .expect("second valid D=8 solution");
    assert_ne!(other.hash, suffix[1].hash);
    let submit = |nonce| journal.submit_nonce(&spend, spend.id(), nonce);
    let (winner, loser, accepted) = thread::scope(|scope| {
        let a = scope.spawn(|| submit(suffix[1].header.nonce));
        let b = scope.spawn(|| submit(other.header.nonce));
        match (a.join().unwrap(), b.join().unwrap()) {
            (Ok(edge), Err(PulseHashNonceError::Stale)) => (&suffix[1], &other, edge),
            (Err(PulseHashNonceError::Stale), Ok(edge)) => (&other, &suffix[1], edge),
            pair => panic!("expected exactly one distinct nonce winner, got {pair:?}"),
        }
    });
    assert_eq!(accepted.tip, winner.hash);
    assert_eq!(accepted.balance + accepted.reserved, accepted.issued);
    for key in ["member", "body"] {
        assert!(journal
            .db
            .get(format!("{key}/{}", loser.hash))
            .unwrap()
            .is_none());
    }
    parent.append(winner).unwrap();
    assert_eq!(journal.commitments().unwrap(), parent.commitments(3));
    drop(journal);
    let history = [suffix[0].clone(), winner.clone()];
    let journal = PulseHashMaturityJournal::recover(&path, opening.clone(), &history).unwrap();
    assert_eq!(journal.boundary().unwrap(), accepted);
    // Exercise returned I/O errors, separately from the subprocess exit
    // regressions. A failure result is not proof of durable rollback.
    for after_sync in [false, true] {
        let fault_path = path.with_extension(if after_sync {
            "after-sync"
        } else {
            "before-batch"
        });
        let writer = PulseHashMaturityJournal::create(&fault_path, opening.clone()).unwrap();
        let base = writer.accepted_base().unwrap();
        let first = &suffix[0];
        let failure = writer.publish_with(
            &base,
            "stale maturity proposal".to_owned(),
            |state| state.advance(Step::Extend, first, encode(first)?),
            |state, db| {
                if after_sync {
                    state.persist(db)?;
                }
                Err("injected uncertain storage result".to_owned())
            },
        );
        assert_eq!(failure, Err("injected uncertain storage result".to_owned()));
        assert!(writer.accepted_base().is_err());
        assert!(writer.submit(&base, first).is_err());
        drop(writer);
        let expected = usize::from(after_sync);
        let recovered =
            PulseHashMaturityJournal::recover(&fault_path, opening.clone(), &suffix[..expected])
                .unwrap();
        assert_eq!(
            recovered.commitments().unwrap().generation,
            1 + expected as u64
        );
        assert_eq!(
            recovered.boundary().unwrap().tip,
            if after_sync {
                first.hash.clone()
            } else {
                base.boundary().tip.clone()
            }
        );
        drop(recovered);
        assert!(PulseHashMaturityJournal::recover(
            &fault_path,
            opening.clone(),
            &suffix[..1 - expected],
        )
        .is_err());
        fs::remove_dir_all(fault_path).unwrap();
    }
    // Even identical head and journal records with a valid monetary root
    // cannot substitute a different authenticated order.
    let mut fake: Value =
        serde_json::from_slice(&journal.db.get("head").unwrap().unwrap()).unwrap();
    fake["commitments"]["order"] = json!("0".repeat(64));
    for key in ["head", "journal/7202"] {
        journal
            .db
            .put(key, serde_json::to_vec(&fake).unwrap())
            .unwrap();
    }
    // A cached work read must run the audit itself. Once it fails, new
    // proposals and retries must see an unavailable writer until recovery.
    assert!(journal.boundary().is_err());
    assert!(journal.commitments().is_err());
    assert!(journal
        .build_job(template.header.timestamp_ns, template.transactions.clone())
        .is_err());
    assert!(matches!(
        journal.submit_nonce(&spend, spend.id(), 0),
        Err(PulseHashNonceError::Unavailable(_))
    ));
    drop(journal);
    assert!(PulseHashMaturityJournal::recover(&path, opening, &history).is_err());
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
    let sealed_path = Path::new(&source).with_extension("sealed-interrupted.rocks");
    let pin = sealed_pin(&binding, ns, [3; 32]);
    let startup = authenticate_pin(&pin);
    let sealed_recover = |n| {
        AuthenticatedPulseHashMaturityJournal::recover(
            &sealed_path,
            replay(),
            &suffix[..n],
            &startup,
        )
    };
    let recover = |n| PulseHashMaturityJournal::recover(&interrupted, replay(), &suffix[..n]);
    if let Ok(value) = std::env::var(CHILD_STAGE) {
        let stage: i32 = value.parse().unwrap();
        let index: usize = std::env::var(CHILD_INDEX).unwrap().parse().unwrap();
        assert!(matches!(stage, BEFORE_BATCH | AFTER_SYNC));
        assert!(index < suffix.len());
        if std::env::var_os(CHILD_SEALED).is_some() {
            let journal = sealed_recover(index).unwrap();
            let base = journal.accepted_base(&startup).unwrap();
            STOP.set(stage);
            journal.submit(&startup, &base, &suffix[index]).unwrap();
            panic!("sealed writer returned instead of terminating");
        }
        let journal = recover(index).unwrap();
        let job = journal.prepare_job(&draft(&suffix[index])).unwrap();
        STOP.set(stage);
        journal
            .submit_nonce(&job, job.id(), suffix[index].header.nonce)
            .unwrap();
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
                previous = Some(journal.accepted_base().unwrap());
            } else {
                let retry = journal.submit(previous.as_ref().unwrap(), block);
                assert!(retry.unwrap_err().contains("stale"));
                assert_eq!(journal.boundary().unwrap(), edge);
            }
        }
    }
    fs::remove_dir_all(&interrupted).unwrap();

    // Exercise the new sealed full-body writer at both actual process-exit
    // boundaries without removing the historical retained-nonce crash tests.
    drop(AuthenticatedPulseHashMaturityJournal::create(&sealed_path, replay(), &startup).unwrap());
    for index in 0..suffix.len() {
        for stage in [BEFORE_BATCH, AFTER_SYNC] {
            let status = Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", TEST])
                .env(CHILD_INDEX, index.to_string())
                .env(CHILD_STAGE, stage.to_string())
                .env(CHILD_SEALED, "1")
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(stage));
            let count = index + usize::from(stage == AFTER_SYNC);
            let other = if count == index { index + 1 } else { index };
            assert!(sealed_recover(other).is_err());
            let journal = sealed_recover(count).unwrap();
            let base = journal.accepted_base(&startup).unwrap();
            assert_eq!(edges[count]["tip"], base.boundary().tip);
            assert_eq!(edges[count]["root"], base.boundary().root);
            assert_eq!(
                base.boundary().balance + base.boundary().reserved,
                base.boundary().issued
            );
            assert_eq!(base.commitments().generation, count as u64 + 1);
        }
    }
    fs::remove_dir_all(&sealed_path).unwrap();

    let opening = replay();
    let journal = PulseHashMaturityJournal::create(&path, opening).unwrap();
    let base = journal.accepted_base().unwrap();
    let first = journal.submit(&base, &suffix[0]).unwrap();
    let first_base = journal.accepted_base().unwrap();
    assert_eq!(edges[1]["tip"], first.tip);
    assert_eq!(first.balance, 366_296_897);
    assert!(journal.submit(&base, &suffix[1]).is_err());
    let mut forged = suffix[1].clone();
    forged.transactions[1].fee += 1;
    assert!(journal.submit(&first_base, &forged).is_err());
    assert_eq!(journal.boundary().unwrap(), first);
    let receipt = thread::scope(|scope| {
        let a = scope.spawn(|| journal.submit(&first_base, &suffix[1]));
        let b = scope.spawn(|| journal.submit(&first_base, &suffix[1]));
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
    let receipt_base = journal.accepted_base().unwrap();
    journal.db.delete("journal/7201").unwrap();
    assert!(journal.submit(&receipt_base, &suffix[1]).is_err());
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
    check_authenticated_writer(&path, replay(), suffix, &binding, ns);
}

fn check_authenticated_writer<'a>(
    path: &Path,
    opening: FirstMaturity<'a>,
    suffix: &[BlockEnvelopeV3],
    binding: &ChainBindingV3,
    ns: u64,
) {
    let pin = sealed_pin(binding, ns, [3; 32]);
    let startup = authenticate_pin(&pin);
    let other_pin = sealed_pin(binding, ns, [4; 32]);
    let other = authenticate_pin(&other_pin);
    let genesis = dormant_native_genesis_envelope_v3_ns(binding.chain_id(), ns + 1).unwrap();
    let foreign_binding = ChainBindingV3::new(
        binding.chain_id(),
        hex::decode(genesis.hash).unwrap().try_into().unwrap(),
    )
    .unwrap();
    let foreign_pin = sealed_pin(&foreign_binding, ns + 1, [3; 32]);
    let foreign = authenticate_pin(&foreign_pin);
    assert!(
        AuthenticatedPulseHashMaturityJournal::create(path, opening.clone(), &foreign).is_err()
    );
    assert!(!path.exists());

    let journal =
        AuthenticatedPulseHashMaturityJournal::create(path, opening.clone(), &startup).unwrap();
    let base = journal.accepted_base(&startup).unwrap();
    assert!(journal.accepted_base(&other).is_err());
    assert!(journal.submit(&other, &base, &suffix[0]).is_err());
    assert!(journal.submit(&foreign, &base, &suffix[0]).is_err());
    assert!(journal.replace_terminal(&other, &base, &suffix[1]).is_err());
    assert!(journal
        .replace_pair(&other, &base, &suffix[0], &suffix[1])
        .is_err());
    assert_eq!(journal.accepted_base(&startup).unwrap(), base);

    // Both pins are valid, independently signed configurations of the same
    // chain/genesis and history. Their opaque accepted bases cannot alias.
    let other_path = path.with_extension("other-pin.rocks");
    let other_journal =
        AuthenticatedPulseHashMaturityJournal::create(&other_path, opening.clone(), &other)
            .unwrap();
    let other_base = other_journal.accepted_base(&other).unwrap();
    assert_eq!(other_base.commitments(), base.commitments());
    assert_eq!(other_base.boundary(), base.boundary());
    assert_ne!(other_base, base);
    assert!(journal
        .submit(&startup, &other_base, &suffix[0])
        .unwrap_err()
        .contains("stale"));
    drop(other_journal);
    fs::remove_dir_all(other_path).unwrap();

    journal.submit(&startup, &base, &suffix[0]).unwrap();
    let release = journal.accepted_base(&startup).unwrap();
    let mut invalid = suffix[1].clone();
    invalid.transactions[1].fee += 1;
    assert!(journal.submit(&startup, &release, &invalid).is_err());
    assert_eq!(journal.accepted_base(&startup).unwrap(), release);
    let receipt = thread::scope(|scope| {
        let a = scope.spawn(|| journal.submit(&startup, &release, &suffix[1]));
        let b = scope.spawn(|| journal.submit(&startup, &release, &suffix[1]));
        match (a.join().unwrap(), b.join().unwrap()) {
            (Ok(edge), Err(e)) | (Err(e), Ok(edge)) => {
                assert!(e.contains("stale"));
                edge
            }
            result => panic!("expected exactly one sealed receipt, got {result:?}"),
        }
    });
    let prior = journal.accepted_base(&startup).unwrap();
    assert_eq!(prior.boundary(), &receipt);
    assert_eq!(
        journal.journal.db.get(STARTUP_PIN_KEY).unwrap().unwrap(),
        pin.payload()
    );
    drop(journal);

    assert!(PulseHashMaturityJournal::recover(path, opening.clone(), suffix).is_err());
    assert!(
        AuthenticatedPulseHashMaturityJournal::recover(path, opening.clone(), suffix, &other)
            .is_err()
    );
    let journal =
        AuthenticatedPulseHashMaturityJournal::recover(path, opening.clone(), suffix, &startup)
            .unwrap();
    assert_eq!(journal.accepted_base(&startup).unwrap(), prior);

    let pins: Value = serde_json::from_str(include_str!(
        "../../../../../docs/fixtures/pulsehash_v1_1_maturity_siblings_d8.json"
    ))
    .unwrap();
    let mut lower = suffix[1].clone();
    lower.transactions.truncate(1);
    lower.header.merkle_root = pins["merkle_root"].as_str().unwrap().into();
    lower.header.state_root = pins["lower"]["state_root"].as_str().unwrap().into();
    lower.header.nonce = pins["lower"]["nonce"].as_u64().unwrap();
    lower.hash = pins["lower"]["hash"].as_str().unwrap().into();
    assert!(journal.replace_terminal(&other, &prior, &lower).is_err());
    assert_eq!(journal.accepted_base(&startup).unwrap(), prior);
    let edge = journal.replace_terminal(&startup, &prior, &lower).unwrap();
    assert_eq!(edge.tip, lower.hash);
    assert_eq!(edge.root, lower.header.state_root);
    assert_eq!(edge.balance + edge.reserved, edge.issued);
    assert_eq!(edge.fees, 0);
    drop(journal);

    let history = [suffix[0].clone(), suffix[1].clone(), lower];
    let journal =
        AuthenticatedPulseHashMaturityJournal::recover(path, opening.clone(), &history, &startup)
            .unwrap();
    assert_eq!(journal.accepted_base(&startup).unwrap().boundary(), &edge);
    journal.journal.db.delete(STARTUP_PIN_KEY).unwrap();
    assert!(journal.accepted_base(&startup).is_err());
    assert!(journal.accepted_base(&startup).is_err());
    drop(journal);
    assert!(AuthenticatedPulseHashMaturityJournal::recover(
        path,
        opening.clone(),
        &history,
        &startup
    )
    .is_err());
    // Deleting just the independent pin and renaming the database must
    // not turn sealed records into the historical unsealed format.
    fs::rename(path.join(SEALED_STORE), path.join(STORE)).unwrap();
    assert!(PulseHashMaturityJournal::recover(path, opening.clone(), &history).is_err());
    // An unsealed historical store cannot be adopted by a sealed recovery.
    fs::remove_dir_all(path).unwrap();
    drop(PulseHashMaturityJournal::create(path, opening.clone()).unwrap());
    assert!(AuthenticatedPulseHashMaturityJournal::recover(path, opening, &[], &startup).is_err());
    fs::remove_dir_all(path).unwrap();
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
        let opening = journal.accepted_base().unwrap();
        journal.submit(&opening, release).unwrap();
        let first = journal.accepted_base().unwrap();
        assert!(journal.replace_terminal(&first, winner).is_err());
        let prior = journal.submit(&first, old).unwrap();
        let prior_base = journal.accepted_base().unwrap();
        drop(journal);
        let history = [release.clone(), old.clone(), winner.clone()];
        let journal = recover(&history[..2]).unwrap();
        let reject = |block| journal.replace_terminal(&prior_base, block).unwrap_err();
        assert!(reject(&wrong).contains("root mismatch"));
        assert!(reject(&higher).contains("does not win"));
        assert!(reject(release).contains("direct selected child"));
        assert!(journal.submit(&prior_base, winner).is_err());
        assert_eq!(journal.boundary().unwrap(), prior);
        let receipt = thread::scope(|scope| {
            let a = scope.spawn(|| journal.replace_terminal(&prior_base, winner));
            let b = scope.spawn(|| journal.replace_terminal(&prior_base, winner));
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
        assert!(journal
            .replace_terminal(&journal.accepted_base().unwrap(), &lower)
            .is_err());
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

#[test]
#[ignore = "requires the D=8 maturity history and competing pairs"]
fn two_position_replacement() {
    use serde::Deserialize;
    use sha2::{Digest, Sha256};

    #[derive(Deserialize)]
    struct Branch {
        release: BlockEnvelopeV3,
        signed: BlockEnvelopeV3,
        plain: BlockEnvelopeV3,
        work: String,
    }

    #[derive(Deserialize)]
    struct Cases {
        opening: BlockEnvelopeV3,
        join: usize,
        slow: Branch,
        fast: Branch,
        wrong_root: BlockEnvelopeV3,
        wrong_bits: BlockEnvelopeV3,
    }

    let source = std::env::var("PULSEDAG_PAIR_SOURCE").unwrap();
    let path = Path::new(&source).with_extension("pair.rocks");
    let blocks: Vec<BlockEnvelopeV3> = serde_json::from_slice(&fs::read(&source).unwrap()).unwrap();
    let bytes = fs::read(std::env::var("PULSEDAG_PAIR_CASES").unwrap()).unwrap();
    let cases: Cases = serde_json::from_slice(&bytes).unwrap();
    let (length, expected) = match cases.join {
        6 => (
            7203,
            "37ff949394796b54346b26e14e3fc31c152c2dec055074320ca2fa4c911c1b68",
        ),
        41 => (
            7207,
            "e06421e6da53d51c18783581f00ff2c99a855bd211342c29eb2b4add8621c3f3",
        ),
        _ => panic!("unknown fork"),
    };
    assert_eq!(hex::encode(Sha256::digest(&bytes)), expected);
    assert_eq!(length, blocks.len());
    let chain = cases.opening.chain_id.as_str();
    let ns = 1_800_000_000_000_000_001;
    let genesis = dormant_native_genesis_envelope_v3_ns(chain, ns).unwrap();
    let hash = hex::decode(&genesis.hash).unwrap().try_into().unwrap();
    let binding = ChainBindingV3::new(chain, hash).unwrap();
    let mut fork = BTreeMap::from([(genesis.hash.clone(), genesis)]);
    for block in &blocks[..cases.join] {
        assert!(fork.insert(block.hash.clone(), block.clone()).is_none());
    }
    let replay = || {
        let mut view = start_first_maturity_study(
            &binding,
            ns,
            &blocks[cases.join - 1].hash,
            &fork,
            DormantGd08OrdinaryHypothesisV3::EligibleOnly,
        )
        .unwrap();
        for block in &blocks[cases.join..length - 3] {
            view.append(block).unwrap();
        }
        view.append(&cases.opening).unwrap();
        assert_eq!(view.boundary().score, OPENING);
        view
    };
    let opening = replay();
    let slow = &cases.slow;
    let fast = &cases.fast;
    assert_eq!(slow.work, "73786985090932277248");
    assert_eq!(fast.work, "74265348547247645134");
    assert_eq!(slow.plain.header.difficulty, 0x207f_ffff);
    assert_eq!(fast.plain.header.difficulty, 0x207e_5c90);
    let restore = |history: &[BlockEnvelopeV3]| {
        PulseHashMaturityJournal::recover(&path, opening.clone(), history)
    };

    for (old, winner, fee) in [
        (&slow.signed, &fast.plain, 0),
        (&slow.plain, &fast.signed, 1),
    ] {
        let history = [
            slow.release.clone(),
            old.clone(),
            fast.release.clone(),
            winner.clone(),
        ];
        assert!(winner.hash > old.hash);
        if let Ok(value) = std::env::var(CHILD_STAGE) {
            let stage = value.parse::<i32>().unwrap();
            assert!(matches!(stage, BEFORE_BATCH | AFTER_SYNC));
            let journal = restore(&history[..2]).unwrap();
            let base = journal.accepted_base().unwrap();
            STOP.set(stage);
            journal.replace_pair(&base, &fast.release, winner).unwrap();
            panic!("pair switch did not stop at the armed boundary");
        }
        let journal = PulseHashMaturityJournal::create(&path, opening.clone()).unwrap();
        let base = journal.accepted_base().unwrap();
        journal.submit(&base, &slow.release).unwrap();
        let release = journal.accepted_base().unwrap();
        assert!(journal
            .replace_pair(&release, &fast.release, winner)
            .is_err());
        let prior = journal.submit(&release, old).unwrap();
        let prior_base = journal.accepted_base().unwrap();
        drop(journal);

        // A better ID cannot outweigh more verified work. Check the reverse
        // direction during replay, before any database rows are consulted.
        let reversed = [
            fast.release.clone(),
            winner.clone(),
            slow.release.clone(),
            old.clone(),
        ];
        assert!(matches!(restore(&reversed), Err(e) if e.contains("does not win")));
        let journal = restore(&history[..2]).unwrap();
        let reject = |second| {
            journal
                .replace_pair(&prior_base, &fast.release, second)
                .unwrap_err()
        };
        assert!(reject(old).contains("direct selected child"));
        assert!(reject(&cases.wrong_bits).contains("differs from selected-parent target"));
        assert!(reject(&cases.wrong_root).contains("root mismatch"));
        assert_eq!(journal.boundary().unwrap(), prior);

        if fee == 0 {
            drop(journal);
            // Abrupt exits do not run the writer's destructors.
            for stage in [BEFORE_BATCH, AFTER_SYNC] {
                let status = Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--ignored",
                        "--exact",
                        "pulsehash_history_disk::maturity::tests::two_position_replacement",
                    ])
                    .env(CHILD_STAGE, stage.to_string())
                    .status()
                    .unwrap();
                assert_eq!(status.code(), Some(stage));
                if stage == BEFORE_BATCH {
                    assert!(restore(&history).is_err());
                    assert_eq!(restore(&history[..2]).unwrap().boundary().unwrap(), prior);
                }
            }
        } else {
            let switch = || journal.replace_pair(&prior_base, &fast.release, winner);
            thread::scope(|scope| {
                let a = scope.spawn(switch);
                let b = scope.spawn(switch);
                match (a.join().unwrap(), b.join().unwrap()) {
                    (Ok(edge), Err(e)) | (Err(e), Ok(edge)) => {
                        assert!(e.contains("stale"));
                        assert_eq!(edge.tip, winner.hash);
                    }
                    other => panic!("expected exactly one pair receipt, got {other:?}"),
                }
            });
            drop(journal);
        }
        assert!(restore(&history[..2]).is_err());
        assert!(restore(&history[..3]).is_err());
        assert!(restore(&history[2..]).is_err());
        let journal = PulseHashMaturityJournal::recover(&path, replay(), &history).unwrap();
        let edge = journal.boundary().unwrap();
        assert_eq!(edge.tip, winner.hash);
        assert_eq!(edge.root, winner.header.state_root);
        assert_eq!(edge.fees, fee);
        assert_eq!(edge.balance, 732_593_794 - fee);
        assert_eq!(edge.reserved, 2_637_337_660_649 + fee);
        assert_eq!(edge.issued, 2_638_070_254_443);
        assert_eq!(edge.balance + edge.reserved, edge.issued);
        assert!(journal
            .replace_pair(&prior_base, &fast.release, winner)
            .unwrap_err()
            .contains("stale"));
        assert!(journal
            .replace_terminal(&journal.accepted_base().unwrap(), &fast.plain)
            .is_err());
        assert!(journal
            .replace_pair(&journal.accepted_base().unwrap(), &slow.release, old)
            .is_err());
        for (i, block) in history.iter().enumerate() {
            for prefix in ["body", "member"] {
                assert_eq!(
                    journal
                        .db
                        .get(format!("{prefix}/{}", block.hash))
                        .unwrap()
                        .is_some(),
                    i >= 2
                );
            }
        }
        for (slot, block) in history[2..].iter().enumerate() {
            let key = format!("journal/{}", OPENING + 1 + slot as u64);
            let record: Value =
                serde_json::from_slice(&journal.db.get(key).unwrap().unwrap()).unwrap();
            assert_eq!(record["generation"], 4);
            assert_eq!(record["tip"], block.hash);
        }
        journal.db.delete("displaced_release").unwrap();
        drop(journal);
        assert!(restore(&history).is_err());
        fs::remove_dir_all(&path).unwrap();

        // The sealed path must also support a genuinely winning two-body
        // replacement, preserving the pin in both rewritten journal rows.
        if fee == 1 {
            let pin = sealed_pin(&binding, ns, [3; 32]);
            let startup = authenticate_pin(&pin);
            let other_pin = sealed_pin(&binding, ns, [4; 32]);
            let other = authenticate_pin(&other_pin);
            let sealed =
                AuthenticatedPulseHashMaturityJournal::create(&path, opening.clone(), &startup)
                    .unwrap();
            let base = sealed.accepted_base(&startup).unwrap();
            sealed.submit(&startup, &base, &history[0]).unwrap();
            let base = sealed.accepted_base(&startup).unwrap();
            sealed.submit(&startup, &base, &history[1]).unwrap();
            let base = sealed.accepted_base(&startup).unwrap();
            assert!(sealed
                .replace_pair(&other, &base, &history[2], &history[3])
                .is_err());
            assert_eq!(sealed.accepted_base(&startup).unwrap(), base);
            let receipt = sealed
                .replace_pair(&startup, &base, &history[2], &history[3])
                .unwrap();
            assert_eq!(receipt, edge);
            for score in [OPENING, OPENING + 1, OPENING + 2] {
                let key = format!("journal/{score}");
                let row: Value =
                    serde_json::from_slice(&sealed.journal.db.get(key).unwrap().unwrap()).unwrap();
                assert_eq!(
                    row["schema"],
                    "pulsehash-d8-maturity-authenticated-study-v1"
                );
                assert_eq!(row["startup_pin"], hex::encode(pin.payload()));
            }
            drop(sealed);
            assert!(AuthenticatedPulseHashMaturityJournal::recover(
                &path,
                opening.clone(),
                &history[..2],
                &startup,
            )
            .is_err());
            let sealed = AuthenticatedPulseHashMaturityJournal::recover(
                &path,
                opening.clone(),
                &history,
                &startup,
            )
            .unwrap();
            assert_eq!(sealed.accepted_base(&startup).unwrap().boundary(), &receipt);
            drop(sealed);
            fs::remove_dir_all(&path).unwrap();
        }
    }
}

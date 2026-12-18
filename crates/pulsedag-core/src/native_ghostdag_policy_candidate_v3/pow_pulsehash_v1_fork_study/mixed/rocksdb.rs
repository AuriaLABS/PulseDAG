//! Run before and after the storage crate's RocksDB restart test.

use super::*;
use std::{fs, path::Path};

const SIGNATURE_BYTES: usize = 64 + ml_dsa_65::SIGNATURE_BYTES;
const BLOCK_BYTES: usize = 16 * 1024;

fn seal(case: &Case) -> String {
    format!(
        "pulsehash-rocksdb-study-v1\n{}\n{}\n{}\n",
        case.chain, case.genesis, case.config
    )
}

fn export_case(path: &Path, case: &Case, local: &Local, blocks: &[BlockEnvelopeV3]) {
    fs::create_dir(path).unwrap();
    let (claim, _) = checkpoint(case, local);
    let bytes = serde_json::to_vec(&blocks[..16]).unwrap();
    assert!(bytes.len() <= LIMIT as usize);
    let digest: [u8; 32] = Sha256::digest(&bytes).into();
    assert_eq!(digest, raw(&case.snapshot));
    let mut signature = claim.signature.ed25519.to_vec();
    signature.extend(claim.signature.ml_dsa_65);
    assert_eq!(signature.len(), SIGNATURE_BYTES);
    fs::write(path.join("seal"), seal(case)).unwrap();
    fs::write(path.join("checkpoint"), bytes).unwrap();
    fs::write(path.join("signature"), signature).unwrap();
    for (index, block) in blocks.iter().enumerate().skip(16) {
        let bytes = serde_json::to_vec(block).unwrap();
        assert!(bytes.len() <= BLOCK_BYTES);
        fs::write(path.join(format!("block-{}", index + 1)), bytes).unwrap();
    }
    println!(
        "PASS fixture export divisor={} control={} precision={}",
        local.divisor, case.control, case.precision
    );
}

fn read_signature(bytes: &[u8]) -> HybridAuthSignature {
    assert_eq!(bytes.len(), SIGNATURE_BYTES);
    HybridAuthSignature {
        ed25519: bytes[..64].try_into().unwrap(),
        ml_dsa_65: bytes[64..].to_vec(),
    }
}

// Fixed history only. The branch forks before the signed spend at slot 10.
// Its parent state must be reconstructed independently of the live UTXOs.
fn late_branch(local: &Local, prefix: &[BlockEnvelopeV3]) -> Vec<BlockEnvelopeV3> {
    let keys = Keys::new(17, 35);
    let mut branch = advance(local, local.opening.clone(), &prefix[..9]).unwrap();
    let mut parent = prefix[8].hash.clone();
    let mut late = Vec::new();
    for (index, template) in prefix[9..11].iter().enumerate() {
        let mut block = template.clone();
        block.header.parents = vec![parent];
        let coin = branch.values().next().unwrap();
        let tx = keys.spend(coin, 101 + index, &local.binding);
        assert!(apply(&mut branch, &tx, &local.binding, block.header.height));
        block.transactions.truncate(1);
        block.transactions.push(tx);
        block.header.state_root = root(&branch);
        let witness = witness_root(&block.transactions, &local.binding, BUDGET).unwrap();
        block.header.merkle_root = witness;
        block.hash = local.mine(&mut block.header);
        parent = block.hash.clone();
        late.push(block);
    }
    late
}

fn check_late_merge(local: &Local, prefix: &[BlockEnvelopeV3], next: &BlockEnvelopeV3) {
    let late = late_branch(local, prefix);
    let prior = advance(local, local.opening.clone(), &prefix[..9]).unwrap();
    let live = advance(local, prior.clone(), &prefix[9..]).unwrap();
    assert!(matches!(advance(local, live, &late), Err("spend")));
    let orphan = advance(local, prior.clone(), &late[1..]);
    assert!(matches!(orphan, Err("spend")));
    advance(local, prior.clone(), &late).unwrap();
    for index in 0..2 {
        let mut bad = late.clone();
        let input = &mut bad[index].transactions[1].inputs[0];
        let mut sig = decode_hybrid_signature_v1(&input.signature).unwrap();
        sig.ml_dsa_65[0] ^= 1;
        input.signature = encode_hybrid_signature_v1(&sig.ed25519, &sig.ml_dsa_65).unwrap();
        assert!(matches!(advance(local, prior.clone(), &bad), Err("spend")));
    }
    let mut merge = next.clone();
    merge.header.parents.push(late[1].hash.clone());
    merge.header.parents.sort();
    merge.hash = local.mine(&mut merge.header);
    let mut rows = prefix.to_vec();
    rows.extend(late.iter().cloned());
    rows.push(merge.clone());
    let mut headers = BTreeMap::from([(local.study.root.clone(), local.study.initial.clone())]);
    for block in &rows {
        check_envelope(block, &local.binding, BUDGET).unwrap();
        check_reward(&block.transactions, &local.binding).unwrap();
        headers.insert(block.hash.clone(), block.header.clone());
    }
    // Deliver child before parent. The missing parent must prevent scoring.
    let mut input: Vec<_> = prefix.iter().map(|b| b.header.clone()).collect();
    input.push(late[1].header.clone());
    let study = &local.study;
    let precision = u32::from(local.precision);
    let replay = |rows: &[_]| study.replay_with_divisor(rows, precision, local.divisor);
    assert_eq!(replay(&input), Err("missing parent"));
    input.push(late[0].header.clone());
    input.push(merge.header.clone());
    let trial = replay(&input).unwrap();
    let meta = &trial.blocks[&merge.hash];
    assert_eq!(meta.selected_parent.as_ref(), Some(&prefix[15].hash));
    assert_eq!(meta.blue_score, merge.header.blue_score);
    assert_eq!(meta.merge_reds.len(), 2);
    for block in &late {
        assert!(meta.merge_reds.contains(&block.hash));
    }
    let order = order_replayed_study(&study.chain, &study.root, &merge.hash, &headers, &trial);
    let (view, accepted, excluded) = replay_effects(local, &rows, order.unwrap().ordered);
    assert_eq!(accepted, [10, 17]);
    assert_eq!(excluded, [101, 102]);
    assert_eq!(root(&view), next.header.state_root);
    println!("PASS late conflict {}", local.study.chain);
}

fn replay_effects(
    local: &Local,
    rows: &[BlockEnvelopeV3],
    ids: Vec<String>,
) -> (View, Vec<u64>, Vec<u64>) {
    let mut view = local.opening.clone();
    let mut accepted = Vec::new();
    let mut excluded = Vec::new();
    let mut fees = 0;
    for id in ids {
        if id == local.study.root {
            continue;
        }
        let block = rows.iter().find(|b| b.hash == id).unwrap();
        for tx in block.transactions.iter().skip(1) {
            if !view.contains_key(&tx.inputs[0].previous_output) {
                excluded.push(tx.nonce);
                continue;
            }
            assert!(apply(&mut view, tx, &local.binding, block.header.height));
            fees += tx.fee;
            accepted.push(tx.nonce);
        }
    }
    assert_eq!(fees, 2);
    assert_eq!(view.len(), 1);
    assert_eq!(view.values().next().unwrap().amount, 98);
    (view, accepted, excluded)
}

// The same competing pair can win if its branch later has strictly more
// work. Reuse heights, timestamps and target windows from the linear suffix.
fn check_switch(local: &Local, recovered: &[BlockEnvelopeV3]) {
    use crate::native_ghostdag_policy_candidate_v3 as dag;

    let prefix = &recovered[..16];
    let mut branch = late_branch(local, prefix);
    let common = advance(local, local.opening.clone(), &prefix[..9]).unwrap();
    let winner = advance(local, common, &branch).unwrap();
    let expected = root(&winner);
    assert_ne!(expected, recovered[16].header.state_root);
    let old_output = &recovered[16].transactions[1].inputs[0].previous_output;
    assert!(!winner.contains_key(old_output));

    for template in &recovered[11..17] {
        let mut block = template.clone();
        block.header.parents = vec![branch.last().unwrap().hash.clone()];
        block.transactions.truncate(1);
        block.header.state_root = expected.clone();
        let witness = witness_root(&block.transactions, &local.binding, BUDGET).unwrap();
        block.header.merkle_root = witness;
        block.hash = local.mine(&mut block.header);
        branch.push(block);
    }
    let old = &prefix[15].hash;
    let new = &branch.last().unwrap().hash;
    let mut merge = recovered[17].clone();
    merge.header.parents = vec![old.clone(), new.clone()];
    merge.header.parents.sort();
    merge.header.state_root = expected.clone();
    merge.hash = local.mine(&mut merge.header);
    let mut rows = prefix.to_vec();
    rows.extend(branch.iter().cloned());
    rows.push(merge.clone());
    let study = &local.study;
    let mut headers = BTreeMap::from([(study.root.clone(), study.initial.clone())]);
    for block in &rows {
        check_envelope(block, &local.binding, BUDGET).unwrap();
        check_reward(&block.transactions, &local.binding).unwrap();
        headers.insert(block.hash.clone(), block.header.clone());
    }
    let mut input: Vec<_> = rows.iter().map(|b| b.header.clone()).collect();
    let precision = u32::from(local.precision);
    let replay = |rows: &[_]| study.replay_with_divisor(rows, precision, local.divisor);
    let trial = replay(&input).unwrap();
    input.reverse();
    assert_eq!(replay(&input).unwrap(), trial);
    let meta = &trial.blocks[&merge.hash];
    assert_eq!(meta.selected_parent.as_ref(), Some(new));
    assert_eq!(meta.blue_score, merge.header.blue_score);
    assert_eq!(meta.merge_reds.len(), 7);

    // Spine diagnostics only. Monetary effects come from full GD-08 order.
    let change = dag::preview_dormant_v3_candidate_selected_chain_delta(&trial, old, new).unwrap();
    assert_eq!(change.common_selected_ancestor, prefix[8].hash);
    assert_eq!(change.detach_tip_first.len(), 7);
    assert_eq!(change.attach_ancestor_first.len(), 8);
    let work = change.new_tip_blue_work.compare(&change.old_tip_blue_work);
    assert!(work.is_gt());
    let order = order_replayed_study(&study.chain, &study.root, &merge.hash, &headers, &trial);
    let ids = order.unwrap().ordered;
    assert_eq!(ids.len(), rows.len() + 1);
    let (view, accepted, excluded) = replay_effects(local, &rows, ids);
    assert_eq!(accepted, [101, 102]);
    assert_eq!(excluded, [10]);
    assert_eq!(root(&view), expected);
    assert!(!view.contains_key(old_output));
    println!("PASS selected switch {}", study.chain);
}

#[cfg(feature = "pulsehash-study")]
fn check_recovered_jobs(local: &Local, blocks: &[BlockEnvelopeV3]) {
    use crate::pow_v3::pulsehash_cpu_study::CpuProfile;
    use crate::retarget_context_v3::{
        expected_difficulty_for_pulsehash_d8_selected_parent_v3_ns as retarget,
        V3SelectedParentWindowError,
    };

    let study = &local.study;
    let profile = CpuProfile::new(&study.chain).unwrap();
    let mut headers = BTreeMap::from([(study.root.clone(), study.initial.clone())]);
    let mut input = Vec::new();
    for (index, block) in blocks.iter().enumerate() {
        // The fixed suffix is linear. Exclude the candidate and all future
        // headers from the history used to price each successive job.
        if index >= 16 {
            let trial = study.replay_with_divisor(&input, 64, 8).unwrap();
            let mut selected: BTreeMap<_, _> = trial
                .blocks
                .into_iter()
                .map(|(id, meta)| (id, meta.selected_parent))
                .collect();
            let tip = &blocks[index - 1].hash;
            assert_eq!(block.header.parents.as_slice(), std::slice::from_ref(tip));
            let decision = retarget(&profile, &study.root, tip, &headers, &selected).unwrap();
            assert_eq!(decision.expected_bits, block.header.difficulty);
            let mut template = block.header.clone();
            template.nonce = 0;
            let job = profile.prepare(&template, decision.expected_bits).unwrap();
            assert!(job.accepts_submission(&study.chain, &block.header));

            selected.remove(tip);
            assert!(matches!(
                retarget(&profile, &study.root, tip, &headers, &selected),
                Err(V3SelectedParentWindowError::MissingSelection(id)) if &id == tip
            ));
        }
        headers.insert(block.hash.clone(), block.header.clone());
        input.push(block.header.clone());
    }
    println!("PASS recovered D8 jobs 17..32 {}", blocks[31].hash);
}

#[cfg(feature = "pulsehash-study")]
fn check_recovered_gd08(path: &Path, case: &Case, local: &Local, blocks: &[BlockEnvelopeV3]) {
    use crate::native_gd08_hybrid_ordinary_trial_v3::replay_pulsehash_d8;

    let opening: Vec<_> = local.opening.values().cloned().collect();
    let replay = |tip: &BlockId, bodies: &[BlockEnvelopeV3]| {
        replay_pulsehash_d8(&local.binding, START, tip, bodies, BUDGET, &opening)
    };
    let prefix = &blocks[..16];
    assert!(replay(&case.tip, prefix).is_err());
    let mut duplicated = prefix.to_vec();
    duplicated[1] = duplicated[0].clone();
    assert!(replay(&case.checkpoint, &duplicated).is_err());
    let mut altered = blocks.to_vec();
    altered[16].transactions[1].fee += 1;
    assert!(replay(&case.tip, &altered).is_err());

    for (tip, bodies) in [(&case.checkpoint, prefix), (&case.tip, blocks)] {
        let report = replay(tip, bodies).unwrap();
        let mut reversed = bodies.to_vec();
        reversed.reverse();
        assert_eq!(report, replay(tip, &reversed).unwrap());
        let target = path.join(format!("gd08-{}.json", bodies.len()));
        fs::write(target, serde_json::to_vec(&report).unwrap()).unwrap();
    }
}

fn replay_case(path: &Path, case: &Case, local: &Local, blocks: &[BlockEnvelopeV3]) {
    assert_eq!(fs::read_to_string(path.join("seal")).unwrap(), seal(case));
    let (mut claim, pin) = checkpoint(case, local);
    claim.signature = read_signature(&fs::read(path.join("signature")).unwrap());
    let bytes = fs::read(path.join("checkpoint")).unwrap();
    let token = read(&claim, &pin, None, &bytes[..], LIMIT).unwrap();
    assert!(token.verdict().snapshot_bytes_verified);
    assert!(!token.verdict().checkpoint_restore_authorized);
    let suffix: Vec<BlockEnvelopeV3> = (17..=32)
        .rev()
        .map(|n| {
            let frame = fs::read(path.join(format!("block-{n}"))).unwrap();
            assert!(frame.len() <= BLOCK_BYTES);
            serde_json::from_slice(&frame).unwrap()
        })
        .collect();
    assert_resumed_matches(
        case,
        local,
        blocks,
        &pin.expected_payload,
        token.bytes(),
        suffix.iter().cloned(),
    );

    let corrupted = fs::read(path.join("corrupted-checkpoint")).unwrap();
    assert!(read(&claim, &pin, None, &corrupted[..], LIMIT).is_err());
    let mut corrupt_claim = claim;
    let signature = fs::read(path.join("corrupted-signature")).unwrap();
    corrupt_claim.signature = read_signature(&signature);
    assert!(read(&corrupt_claim, &pin, None, &bytes[..], LIMIT).is_err());

    let mut combined: Vec<BlockEnvelopeV3> = serde_json::from_slice(token.bytes()).unwrap();
    combined.extend(suffix.into_iter().rev());
    #[cfg(feature = "pulsehash-study")]
    if local.divisor == 8 {
        check_recovered_jobs(local, &combined);
        check_recovered_gd08(path, case, local, &combined);
    }
    if local.schedule == SPENDS {
        check_late_merge(local, &combined[..16], &combined[16]);
        check_switch(local, &combined);
    }
    let foreign = fs::read(path.join("foreign-17")).unwrap();
    combined[16] = serde_json::from_slice(&foreign).unwrap();
    assert_eq!(verify(local, &combined), Err("envelope"));
    println!(
        "PASS disk replay divisor={} control={} precision={} tip={} order={} state={}",
        local.divisor, case.control, case.precision, case.tip, case.final_order, case.state
    );
}

#[test]
#[ignore = "run scripts/test_pulsehash_rocksdb.py"]
fn pulsehash_rocksdb_fixture_exchange() {
    let path = std::env::var_os("PULSEHASH_ROCKSDB_EXCHANGE").unwrap();
    let path = Path::new(&path);
    let phase = std::env::var("PULSEHASH_ROCKSDB_PHASE").unwrap();
    let stage = path.join(&phase);
    let baseline = cases().into_iter().chain(conflicts()).map(|case| (case, 2));
    let candidate = d8_cases().into_iter().map(|case| (case, 8));
    for (index, (case, divisor)) in baseline.chain(candidate).enumerate() {
        let (local, blocks) = build_with_divisor(&case, divisor);
        let fixture = stage.join(index.to_string());
        match phase.as_str() {
            "source" => export_case(&fixture, &case, &local, &blocks),
            "restored" => replay_case(&fixture, &case, &local, &blocks),
            _ => panic!("unknown RocksDB study phase"),
        }
    }
}

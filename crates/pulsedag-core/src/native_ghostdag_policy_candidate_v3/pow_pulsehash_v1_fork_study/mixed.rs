//! Offline mixed-color fork, spend-only state and authenticated prefix replay.
//! No network, issuance, maturity, settlement or restoration authority.

use super::*;
use crate::{
    block_envelope_v3::{
        inspect_dormant_native_hybrid_witness_root_v3 as witness_root,
        validate_dormant_native_hybrid_witness_envelope_v3 as check_envelope, BlockEnvelopeV3,
        DormantNativeHybridBodyBudgetV3,
    },
    hybrid_authorization::{sign_hybrid, HybridAuthSignature},
    ml_dsa_65,
    native_gd08_order_kernel_v3::order_replayed_study,
    native_v3_checkpoint_external_signature::{
        dormant_native_v3_hybrid_checkpoint_preimage as preimage,
        NativeV3ExternallyTrustedHybridCheckpointPin as Pin,
        NativeV3HybridCheckpointClaim as Claim, NativeV3HybridCheckpointPayload as Payload,
        NativeV3HybridCheckpointSigner as Signer,
        NativeV3PreviousAuthenticatedPosition as Position,
    },
    native_v3_checkpoint_snapshot_bytes_trial as snapshot,
    pow_pulsehash_v1::tests::fork_study_spec_digest,
    pqc::{
        address_from_hybrid_public_key_v1, decode_hybrid_signature_v1, encode_hybrid_public_key_v1,
        encode_hybrid_signature_v1, pq_address_from_commitment_v1,
    },
    pulsehash_startup_study::StartupPin,
    reward_settlement_v3::{
        build_dormant_hybrid_reward_claim_v3 as reward,
        validate_dormant_hybrid_non_genesis_reward_v3 as check_reward,
    },
    state::UtxoState,
    tx_v3::{
        apply_dormant_hybrid_utxo_spend_v3, compute_txid_v3, compute_wtxid_v3, signing_message_v3,
        ChainBindingV3, TRANSACTION_VERSION_V3,
    },
    types::{OutPoint, Transaction, TxInput, TxOutput, Utxo},
};
use snapshot::read_dormant_verified_hybrid_checkpoint_bytes as read;
use zeroize::Zeroizing;

mod k32;
mod rocksdb;

const RULES: &str = include_str!("../../../../../docs/fixtures/pulsehash_v1_1_work_profile.txt");
const D8_RULES: &str =
    include_str!("../../../../../docs/fixtures/pulsehash_v1_1_work_profile_d8.txt");
const BUDGET: DormantNativeHybridBodyBudgetV3 = DormantNativeHybridBodyBudgetV3 {
    max_transactions: 2,
    max_inputs_and_outputs: 3,
    max_canonical_bytes: 8192,
    max_hybrid_authorizations: 1,
    max_outputs: 2,
};
const LIMIT: u64 = 64 * 1024;
const SPENDS: [usize; 3] = [10, 17, 32];

const CONFLICTS: [usize; 5] = [5, 6, 7, 17, 32];

type View = BTreeMap<OutPoint, Utxo>;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    control: bool,
    precision: u8,
    address: String,
    config: String,
    chain: String,
    genesis: String,
    spends: Vec<[String; 2]>,
    bits: [u32; 32],
    checkpoint: String,
    checkpoint_state: String,
    checkpoint_order: String,
    final_order: String,
    snapshot: String,
    signature: String,
    tip: String,
    state: String,
    work: String,
    transcript: String,
}

fn cases() -> [Case; 4] {
    serde_json::from_str(include_str!(
        "../../../../../docs/fixtures/pulsehash_v1_1_mixed.json"
    ))
    .unwrap()
}

fn d8_cases() -> [Case; 2] {
    serde_json::from_str(include_str!(
        "../../../../../docs/fixtures/pulsehash_v1_1_mixed_d8.json"
    ))
    .unwrap()
}

fn conflicts() -> [Case; 4] {
    serde_json::from_str(include_str!(
        "../../../../../docs/fixtures/pulsehash_v1_1_conflicts.json"
    ))
    .unwrap()
}

fn raw(text: &str) -> [u8; 32] {
    hex::decode(text).unwrap().try_into().unwrap()
}

// Fixed public test seeds only. Checkpoint and spending keys are distinct.
struct Keys {
    seed: u8,
    pq: Zeroizing<[u8; ml_dsa_65::SECRET_KEY_BYTES]>,
    public: Signer,
}

impl Keys {
    fn new(seed: u8, pq_seed: u8) -> Self {
        let sk = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
        let (pk, secret) = ml_dsa_65::keygen_from_seed(&[pq_seed; 32]);
        Self {
            seed,
            pq: Zeroizing::new(secret),
            public: Signer {
                ed25519: sk.verifying_key().to_bytes(),
                ml_dsa_65: pk.to_vec(),
            },
        }
    }

    fn sign(&self, bytes: &[u8]) -> HybridAuthSignature {
        sign_hybrid(&[self.seed; 32], &self.pq[..], bytes).unwrap()
    }

    fn key(&self) -> String {
        encode_hybrid_public_key_v1(&self.public.ed25519, &self.public.ml_dsa_65).unwrap()
    }

    fn spend(&self, coin: &Utxo, n: usize, binding: &ChainBindingV3) -> Transaction {
        let mut tx = Transaction {
            txid: String::new(),
            version: TRANSACTION_VERSION_V3,
            inputs: vec![TxInput {
                previous_output: coin.outpoint.clone(),
                public_key: self.key(),
                signature: String::new(),
            }],
            outputs: vec![TxOutput {
                address: coin.address.clone(),
                amount: coin.amount - 1,
            }],
            fee: 1,
            nonce: n as u64,
        };
        let sig = self.sign(&signing_message_v3(&tx, binding).unwrap());
        tx.inputs[0].signature = encode_hybrid_signature_v1(&sig.ed25519, &sig.ml_dsa_65).unwrap();
        tx.txid = compute_txid_v3(&tx, binding).unwrap();
        tx
    }
}

fn root(view: &View) -> String {
    let mut state = UtxoState::default();
    for (outpoint, coin) in view {
        state.utxos.insert(outpoint.clone(), coin.clone());
        let index = state.address_index.entry(coin.address.clone()).or_default();
        index.push(outpoint.clone());
    }
    state.compute_state_root_v3().unwrap()
}

// This prestate is pinned outside genesis. No credit for the reward claims.
fn opening(address: &str) -> View {
    let outpoint = OutPoint {
        txid: "aa".repeat(32),
        index: 0,
    };
    let coin = Utxo {
        outpoint: outpoint.clone(),
        address: address.into(),
        amount: 100,
        coinbase: false,
        height: 0,
    };
    View::from([(outpoint, coin)])
}

fn config(p: u8, opening_root: &str, divisor: i64) -> Option<Vec<u8>> {
    if !matches!(p, 0 | 64) {
        return None;
    }
    let mut out = b"PulseDAG/PulseHash/fork-config/v2".to_vec();
    out.extend(study_config(K as u32)?);
    let rules = match divisor {
        2 => RULES,
        8 => D8_RULES,
        _ => return None,
    };
    out.extend(Sha256::digest(rules.replace("\r\n", "\n").as_bytes()));
    out.push(p);
    out.extend(raw(opening_root));
    Some(out)
}

// The test chooses both parameters locally. No precision comes from a block.
struct Local {
    study: Study,
    binding: ChainBindingV3,
    precision: u8,
    divisor: i64,
    config_hash: [u8; 32],
    opening: View,
    schedule: &'static [usize],
}

impl Local {
    fn new(control: bool, precision: u8, address: &str) -> Self {
        Self::with_divisor(control, precision, address, 2)
    }

    fn with_divisor(control: bool, precision: u8, address: &str, divisor: i64) -> Self {
        let opening = opening(address);
        let bytes = config(precision, &root(&opening), divisor).unwrap();
        let study = Study::with_config(control, &bytes);
        let binding = ChainBindingV3::new(&study.chain, raw(&study.root)).unwrap();
        Self {
            study,
            binding,
            precision,
            divisor,
            config_hash: Sha256::digest(bytes).into(),
            opening,
            schedule: &SPENDS,
        }
    }

    fn mine(&self, h: &mut BlockHeaderV3) -> String {
        let target = target_from_bits(h.difficulty);
        for nonce in 0..1024 {
            h.nonce = nonce;
            let hash = self.study.digest(h).unwrap();
            if compare_pow_hash_to_target(&hash, &target) {
                return compute_block_hash_v3(h, &self.study.chain).unwrap();
            }
        }
        panic!("fixture nonce budget exhausted");
    }
}

// One-based construction positions including a 3-parent merge at 9.
// Both side branches are claim-only. Spends occur strictly after the join.
fn parents(n: usize) -> Vec<usize> {
    match n {
        1 | 3 | 8 => vec![0],
        5 => vec![2, 4],
        6 => vec![2],
        9 => vec![5, 7, 8],
        _ => vec![n - 1],
    }
}

fn apply(view: &mut View, tx: &Transaction, binding: &ChainBindingV3, height: u64) -> bool {
    let eligible = view.keys().cloned().collect();
    matches!(
        apply_dormant_hybrid_utxo_spend_v3(tx, binding, view, &eligible, height),
        Ok(1)
    )
}

fn build(case: &Case) -> (Local, Vec<BlockEnvelopeV3>) {
    build_with_divisor(case, 2)
}

fn build_with_divisor(case: &Case, divisor: i64) -> (Local, Vec<BlockEnvelopeV3>) {
    let keys = Keys::new(17, 35);
    let account = address_from_hybrid_public_key_v1(&keys.key()).unwrap();
    assert_eq!(account, case.address);
    let mut local = Local::with_divisor(case.control, case.precision, &account, divisor);
    if case.spends.len() == CONFLICTS.len() {
        local.schedule = &CONFLICTS;
    }
    assert_eq!(case.spends.len(), local.schedule.len());
    let mut winner = None;
    assert_eq!(local.config_hash, raw(&case.config));
    assert_eq!(local.study.chain, case.chain);
    assert_eq!(local.study.root, case.genesis);

    let mut view = local.opening.clone();
    let mut ids = vec![case.genesis.clone()];
    let beneficiary = pq_address_from_commitment_v1(&[0x55; 32]);
    let mut blocks = Vec::new();
    let mut transcript = Sha256::new();
    for n in 1..=32 {
        let mut h = local.study.initial.clone();
        h.parents = parents(n).iter().map(|&i| ids[i].clone()).collect();
        h.parents.sort();
        h.height = match n {
            1 | 3 | 8 => 1,
            2 | 4 => 2,
            5 | 6 => 3,
            7 => 4,
            _ => n as u64 - 4,
        };
        h.blue_score = match n {
            5 => 5,
            9.. => n as u64 - 2,
            _ => h.height,
        };
        h.timestamp_ns = START + TICK * h.height;
        if matches!(n, 1 | 2 | 6 | 7) {
            h.timestamp_ns = START + TICK / 2 * h.height;
        } else if n == 8 {
            h.timestamp_ns = START + 3 * TICK / 2;
        }
        h.difficulty = case.bits[n - 1];
        let mut txs = vec![reward(&beneficiary, n as u64, &local.binding).unwrap()];
        if local.schedule == CONFLICTS {
            match n {
                6 => winner = Some(std::mem::replace(&mut view, local.opening.clone())),
                8 => view = local.opening.clone(),
                9 => view = winner.take().unwrap(),
                _ => {}
            }
        }
        if let Some(i) = local.schedule.iter().position(|&slot| slot == n) {
            let tx = keys.spend(view.values().next().unwrap(), n, &local.binding);
            assert_eq!(tx.txid, case.spends[i][0]);
            let witness = compute_wtxid_v3(&tx, &local.binding).unwrap();
            assert_eq!(witness, case.spends[i][1]);
            assert!(apply(&mut view, &tx, &local.binding, h.height));
            txs.push(tx);
        }
        h.state_root = root(&view);
        h.merkle_root = witness_root(&txs, &local.binding, BUDGET).unwrap();
        let hash = local.mine(&mut h);
        transcript.update(raw(&hash));
        transcript.update(local.study.digest(&h).unwrap());
        ids.push(hash.clone());
        blocks.push(BlockEnvelopeV3 {
            chain_id: case.chain.clone(),
            hash,
            header: h,
            transactions: txs,
        });
    }
    assert_eq!(hex::encode(transcript.finalize()), case.transcript);
    assert_eq!(ids[16], case.checkpoint);
    assert_eq!(ids[32], case.tip);
    (local, blocks)
}

// The claim nonce labels a slot in this fixed fixture only. Verify the entire
// graph, every body and the exact slot-to-parent map before applying any spend.
fn verify(
    local: &Local,
    blocks: &[BlockEnvelopeV3],
) -> Result<CandidateGhostdagEvaluation, &'static str> {
    if !matches!(blocks.len(), 16 | 32) {
        return Err("length");
    }
    let mut ids = vec![local.study.root.clone()];
    let mut headers = Vec::new();
    for (i, block) in blocks.iter().enumerate() {
        let n = i + 1;
        check_envelope(block, &local.binding, BUDGET).map_err(|_| "envelope")?;
        let txs = &block.transactions;
        let claim = check_reward(txs, &local.binding).map_err(|_| "reward")?;
        let count = 1 + usize::from(local.schedule.contains(&n));
        if claim.nonce != n as u64 || txs.len() != count {
            return Err("schedule");
        }
        let mut expected = parents(n).iter().map(|&j| &ids[j]).collect::<Vec<_>>();
        expected.sort_unstable();
        if !block.header.parents.iter().eq(expected) {
            return Err("ancestry");
        }
        headers.push(block.header.clone());
        ids.push(block.hash.clone());
    }
    local
        .study
        .replay_with_divisor(&headers, u32::from(local.precision), local.divisor)
}

// Validate each branch against its own parent before resolving conflicts.
// For this fixed topology, both parents of slot 5 still have the opening view.
fn branch_views(local: &Local, blocks: &[BlockEnvelopeV3]) -> Result<(), &'static str> {
    let mut views = vec![local.opening.clone()];
    for (index, block) in blocks.iter().enumerate() {
        let mut view = views[parents(index + 1)[0]].clone();
        for tx in block.transactions.iter().skip(1) {
            if !apply(&mut view, tx, &local.binding, block.header.height) {
                return Err("branch spend");
            }
        }
        if root(&view) != block.header.state_root {
            return Err("branch state");
        }
        views.push(view);
    }
    Ok(())
}

fn resolve(local: &Local, blocks: &[BlockEnvelopeV3]) -> Result<View, &'static str> {
    let trial = verify(local, blocks)?;
    branch_views(local, blocks)?;
    let study = &local.study;
    let tip = &blocks.last().unwrap().hash;
    let mut headers = BTreeMap::from([(study.root.clone(), study.initial.clone())]);
    for block in blocks {
        headers.insert(block.hash.clone(), block.header.clone());
    }
    let order = order_replayed_study(&study.chain, &study.root, tip, &headers, &trial).unwrap();
    let mut view = local.opening.clone();
    let mut skipped = Vec::new();
    let mut fees = 0;
    for id in order.ordered {
        if id == study.root {
            continue;
        }
        let block = blocks.iter().find(|b| b.hash == id).unwrap();
        for tx in block.transactions.iter().skip(1) {
            if !view.contains_key(&tx.inputs[0].previous_output) {
                skipped.push(tx.nonce);
                continue;
            }
            if !apply(&mut view, tx, &local.binding, block.header.height) {
                return Err("ordered spend");
            }
            fees += tx.fee;
        }
    }
    assert_eq!(skipped, [6, 7]);
    assert_eq!(fees, if blocks.len() == 16 { 1 } else { 3 });
    assert_eq!(view.len(), 1);
    assert_eq!(view.values().next().unwrap().amount + fees, 100);
    assert_eq!(root(&view), blocks.last().unwrap().header.state_root);
    Ok(view)
}

fn replay_view(local: &Local, blocks: &[BlockEnvelopeV3]) -> Result<View, &'static str> {
    if local.schedule == CONFLICTS {
        resolve(local, blocks)
    } else {
        advance(local, local.opening.clone(), blocks)
    }
}

fn advance(
    local: &Local,
    mut view: View,
    verified: &[BlockEnvelopeV3],
) -> Result<View, &'static str> {
    for block in verified {
        for tx in block.transactions.iter().skip(1) {
            if !apply(&mut view, tx, &local.binding, block.header.height) {
                return Err("spend");
            }
        }
        if block.header.state_root != root(&view) {
            return Err("state");
        }
    }
    Ok(view)
}

fn order_digest(
    local: &Local,
    blocks: &[BlockEnvelopeV3],
    trial: &CandidateGhostdagEvaluation,
) -> [u8; 32] {
    let study = &local.study;
    let tip = &blocks.last().unwrap().hash;
    let mut headers = BTreeMap::from([(study.root.clone(), study.initial.clone())]);
    for block in blocks {
        headers.insert(block.hash.clone(), block.header.clone());
    }
    let order = order_replayed_study(&study.chain, &study.root, tip, &headers, trial).unwrap();
    assert_eq!(order.ordered.len(), blocks.len() + 1);
    assert_eq!((order.blue_count, order.red_count), (3, 2));
    raw(&order.digest)
}

fn check_prefix(
    local: &Local,
    payload: &Payload,
    blocks: &[BlockEnvelopeV3],
) -> Result<(CandidateGhostdagEvaluation, View), &'static str> {
    if blocks.len() != 16 || payload.chain_id != local.study.chain {
        return Err("prefix");
    }
    let trial = verify(local, blocks)?;
    let tip = &blocks[15];
    if raw(&local.study.root) != payload.genesis_hash
        || raw(&tip.hash) != payload.selected_tip_hash
        || payload.checkpoint_hash != payload.selected_tip_hash
        || tip.header.height != payload.position.height
        || trial.blocks[&tip.hash].blue_score != payload.position.blue_score
    {
        return Err("position");
    }
    if order_digest(local, blocks, &trial) != payload.consensus_digest {
        return Err("order");
    }
    let view = replay_view(local, blocks)?;
    if raw(&root(&view)) != payload.monetary_digest {
        return Err("view");
    }
    Ok((trial, view))
}

fn checkpoint(case: &Case, local: &Local) -> (Claim, Pin) {
    // All expected values are pinned before reading the serialized snapshot.
    let payload = Payload {
        chain_id: local.study.chain.clone(),
        genesis_hash: raw(&local.study.root),
        checkpoint_hash: raw(&case.checkpoint),
        selected_tip_hash: raw(&case.checkpoint),
        snapshot_sha256: raw(&case.snapshot),
        consensus_digest: raw(&case.checkpoint_order),
        monetary_digest: raw(&case.checkpoint_state),
        position: Position {
            height: 12,
            blue_score: 14,
            sequence: 1,
        },
    };
    let keys = Keys::new(49, 69);
    let signature = keys.sign(&preimage(&payload, &keys.public).unwrap());
    let mut check = Sha256::new();
    check.update(signature.ed25519);
    check.update(&signature.ml_dsa_65);
    assert_eq!(hex::encode(check.finalize()), case.signature);
    let pin = Pin {
        expected_payload: payload.clone(),
        signer: keys.public.clone(),
    };
    let claim = Claim {
        payload,
        signer: keys.public,
        signature,
    };
    (claim, pin)
}

#[test]
fn mixed_colors_match_independent_pins_and_require_all_side_proofs() {
    let mut chains = BTreeSet::new();
    let mut roots = BTreeSet::new();
    for case in cases() {
        let (local, blocks) = build(&case);
        assert!(chains.insert(local.study.chain.clone()));
        assert!(roots.insert(local.study.root.clone()));
        let trial = verify(&local, &blocks).unwrap();
        let merge = &trial.blocks[&blocks[8].hash];
        assert_eq!(merge.selected_parent.as_ref(), Some(&blocks[4].hash));
        assert_eq!(merge.merge_blues, [blocks[5].hash.clone()]);
        assert_eq!(
            merge.merge_reds,
            [blocks[6].hash.clone(), blocks[7].hash.clone()]
        );
        assert_eq!(merge.blue_score, 7);
        let last = &trial.blocks[&case.tip];
        assert_eq!(last.blue_score, 30);
        assert_eq!(last.blue_work.decimal(), case.work);
        assert_eq!(trial.blocks.len(), 33);

        // One red would overflow two old blues, the other exceeds K itself.
        // Neither one may skip proof verification.
        for i in [6, 7] {
            let mut rows: Vec<_> = blocks.iter().map(|b| b.header.clone()).collect();
            let h = &mut rows[i];
            let t = target_from_bits(h.difficulty);
            for nonce in 0..1024 {
                h.nonce = nonce;
                if !compare_pow_hash_to_target(&local.study.digest(h).unwrap(), &t) {
                    break;
                }
            }
            let p = u32::from(local.precision);
            assert_eq!(local.study.replay(&rows, p), Err("proof"));
        }
        let mut missing = blocks.clone();
        missing.remove(6);
        assert_eq!(verify(&local, &missing), Err("length"));
        let mut bad = blocks.clone();
        bad[7].transactions.clear();
        assert_eq!(verify(&local, &bad), Err("envelope"));
        let view = advance(&local, local.opening.clone(), &blocks).unwrap();
        assert_eq!(root(&view), case.state);
        assert_eq!(view.len(), 1);
        assert_eq!(view.values().next().unwrap().amount, 97);
    }
    assert_eq!(chains.len(), 4);
    assert_eq!(roots.len(), 4);
}

fn assert_resumed_matches(
    case: &Case,
    local: &Local,
    blocks: &[BlockEnvelopeV3],
    payload: &Payload,
    prefix_bytes: &[u8],
    suffix: impl IntoIterator<Item = BlockEnvelopeV3>,
) {
    let expected = verify(local, blocks).unwrap();
    let final_view = replay_view(local, blocks).unwrap();
    // Discard all derived scores and state. Recompute the verified prefix.
    let mut recovered: Vec<BlockEnvelopeV3> = serde_json::from_slice(prefix_bytes).unwrap();
    let (prefix, mid) = check_prefix(local, payload, &recovered).unwrap();
    for (hash, entry) in prefix.blocks {
        assert_eq!(expected.blocks[&hash], entry);
    }
    recovered.extend(suffix);
    recovered[16..].sort_by_key(|b| b.header.height);
    let complete = verify(local, &recovered).unwrap();
    assert_eq!(complete, expected);
    let order = order_digest(local, &recovered, &complete);
    assert_eq!(order, raw(&case.final_order));
    let resumed = advance(local, mid, &recovered[16..]).unwrap();
    assert_eq!(resumed.len(), final_view.len());
    for (outpoint, coin) in &resumed {
        let other = &final_view[outpoint];
        assert_eq!(coin.outpoint, other.outpoint);
        assert_eq!(coin.address, other.address);
        assert_eq!(coin.amount, other.amount);
        assert_eq!(coin.coinbase, other.coinbase);
        assert_eq!(coin.height, other.height);
    }
    assert_eq!(root(&resumed), case.state);
}

#[test]
fn competing_hybrid_spends_require_valid_losing_witnesses() {
    for case in conflicts() {
        let (local, blocks) = build(&case);
        assert_eq!(root(&resolve(&local, &blocks).unwrap()), case.state);
        for slot in [6, 7] {
            for classical in [true, false] {
                let mut bad = blocks.clone();
                let input = &mut bad[slot - 1].transactions[1].inputs[0];
                let mut sig = decode_hybrid_signature_v1(&input.signature).unwrap();
                if classical {
                    sig.ed25519[0] ^= 1;
                } else {
                    sig.ml_dsa_65[0] ^= 1;
                }
                let encoded = encode_hybrid_signature_v1(&sig.ed25519, &sig.ml_dsa_65);
                input.signature = encoded.unwrap();
                assert_eq!(branch_views(&local, &bad), Err("branch spend"));
            }
        }
    }
}

#[test]
fn signed_prefix_then_reversed_suffix_matches_uninterrupted_replay() {
    for case in cases() {
        assert_signed_restart(&case, 2);
    }
}

#[test]
fn d8_profile_rebinds_signed_restart_and_conflicting_spends() {
    let [mixed, conflict] = d8_cases();
    assert_signed_restart(&mixed, 8);

    let (d8, blocks) = build_with_divisor(&conflict, 8);
    assert_eq!(root(&resolve(&d8, &blocks).unwrap()), conflict.state);
    let d2 = Local::new(conflict.control, conflict.precision, &conflict.address);
    assert_ne!(d8.config_hash, d2.config_hash);
    assert_ne!(d8.study.chain, d2.study.chain);
    assert_ne!(d8.study.root, d2.study.root);
    assert_eq!(verify(&d2, &blocks), Err("envelope"));
}

#[test]
fn d8_cpu_job_matches_validated_header_and_rejects_stale_submissions() {
    use crate::pow::{canonical_pow_engine, PowEngine};
    use crate::pow_v3::{
        pulsehash_cpu_study::CpuProfile, v3_pow_preimage_bytes, verify_v3_header_pow,
    };

    let [case, _] = d8_cases();
    let (local, blocks) = build_with_divisor(&case, 8);
    verify(&local, &blocks).unwrap();

    let chain = &local.study.chain;
    let cpu = CpuProfile::new(chain).unwrap();
    let parent = &blocks[0].header;
    let interval = parent.timestamp_ns - local.study.initial.timestamp_ns;
    let expected_bits = study_adjustment(parent.difficulty, interval, 8);
    let old_bits = study_adjustment(parent.difficulty, interval, 2);
    assert_ne!(expected_bits, old_bits);

    let block = &blocks[1];
    let mut candidate = block.header.clone();
    candidate.nonce = 0;
    let job = cpu.prepare(&candidate, expected_bits).unwrap();
    let first = (0..1024).find(|&nonce| job.meets_target(nonce)).unwrap();
    candidate.nonce = first;
    assert!(job.accepts_submission(chain, &candidate));
    assert_eq!(first, block.header.nonce);
    assert_eq!(
        compute_block_hash_v3(&candidate, chain).unwrap(),
        block.hash
    );

    // Advance to a fresh template and try the same job against its new header.
    assert!(!job.matches_candidate(chain, &blocks[2].header));
    let other = Local::new(case.control, case.precision, &case.address);
    assert!(!job.matches_candidate(&other.study.chain, &candidate));

    // Hold the rest of the header fixed while substituting the old target.
    let mut wrong_bits = candidate.clone();
    wrong_bits.difficulty = old_bits;
    assert!(cpu.prepare(&wrong_bits, expected_bits).is_err());
    assert!(!job.matches_candidate(chain, &wrong_bits));

    // The independent Python oracles identify nonce 3 as KHeavyHash-only
    // on this exact v3 header and target.
    candidate.nonce = 3;
    assert!(
        canonical_pow_engine()
            .evaluate_pre_pow_bytes_with_nonce(
                &v3_pow_preimage_bytes(&candidate, chain).unwrap(),
                candidate.nonce,
                candidate.difficulty,
            )
            .accepted
    );
    assert!(verify_v3_header_pow(&candidate, chain).is_err());
    assert!(!job.accepts_submission(chain, &candidate));
}

fn assert_signed_restart(case: &Case, divisor: i64) {
    let (producer, blocks) = build_with_divisor(case, divisor);
    let (claim, pin) = checkpoint(case, &producer);
    let bytes = serde_json::to_vec(&blocks[..16]).unwrap();
    let authority = Keys::new(73, 89);
    let startup_bytes = startup_pin(&producer).payload().to_vec();
    let startup_signature = authority.sign(&startup_bytes);
    drop(producer);

    // A fresh verifier derives its own identity and authenticates it before
    // examining the independent checkpoint authority or snapshot bytes.
    let local = Local::with_divisor(case.control, case.precision, &case.address, divisor);
    let expected = startup_pin(&local);
    assert!(verify_startup_pin(
        &expected,
        &startup_bytes,
        &authority.public,
        &startup_signature,
    ));
    assert!(!verify_startup_pin(
        &expected,
        &startup_bytes,
        &pin.signer,
        &startup_signature,
    ));
    let token = read(&claim, &pin, None, &bytes[..], LIMIT).unwrap();
    let v = token.verdict();
    assert!(v.signature_matches_pinned_key && v.snapshot_bytes_verified);
    assert!(!v.checkpoint_restore_authorized && !v.testnet_or_mainnet_launch_authorized);
    assert!(!v.full_dag_consensus_verified && !v.monetary_replay_verified);

    assert_resumed_matches(
        case,
        &local,
        &blocks,
        &pin.expected_payload,
        token.bytes(),
        blocks[16..].iter().rev().cloned(),
    );

    let prior = Some(claim.payload.position);
    assert!(read(&claim, &pin, prior, &bytes[..], LIMIT).is_err());
    let cap = bytes.len() as u64 - 1;
    assert!(read(&claim, &pin, None, &bytes[..], cap).is_err());
    assert!(read(&claim, &pin, None, &bytes[1..], LIMIT).is_err());
    let mut corrupt = bytes.clone();
    corrupt[10] ^= 1;
    assert!(read(&claim, &pin, None, &corrupt[..], LIMIT).is_err());
    let mut bad = claim.clone();
    bad.signature.ed25519[0] ^= 1;
    assert!(read(&bad, &pin, None, &bytes[..], LIMIT).is_err());
    let mut bad = claim.clone();
    bad.signature.ml_dsa_65[0] ^= 1;
    assert!(read(&bad, &pin, None, &bytes[..], LIMIT).is_err());
}

fn startup_pin(local: &Local) -> StartupPin {
    StartupPin::new(
        local.binding.clone(),
        fork_study_spec_digest(local.study.matrix.is_none()),
        local.config_hash,
    )
    .unwrap()
}

fn verify_startup_pin(
    expected: &StartupPin,
    supplied: &[u8],
    authority: &Signer,
    signature: &HybridAuthSignature,
) -> bool {
    expected
        .authenticate(
            supplied,
            &authority.ed25519,
            &authority.ml_dsa_65,
            signature,
        )
        .is_some()
}

#[test]
fn signed_startup_pin_authenticates_all_four_identity_fields() {
    let authority = Keys::new(73, 89);
    let unrelated = Keys::new(97, 113);
    for case in cases() {
        let local = Local::new(case.control, case.precision, &case.address);
        let expected = startup_pin(&local);
        let signature = authority.sign(expected.payload());
        let check = |payload: &[u8], signature: &HybridAuthSignature| {
            verify_startup_pin(&expected, payload, &authority.public, signature)
        };
        assert!(check(expected.payload(), &signature));

        let foreign = Local::new(!case.control, case.precision, &case.address);
        assert_eq!(local.config_hash, foreign.config_hash);
        let other_profile = startup_pin(&foreign);
        let other_payload = other_profile.payload();
        assert!(!check(other_payload, &authority.sign(other_payload)));

        let expected = expected.payload();
        let fields = expected.len() - 4 * 32;
        for offset in (fields..expected.len()).step_by(32) {
            let mut mutated = expected.to_vec();
            mutated[offset] ^= 1;
            assert!(!check(&mutated, &authority.sign(&mutated)));
        }
        let truncated = &expected[..expected.len() - 1];
        assert!(!check(truncated, &authority.sign(truncated)));
        assert!(!check(expected, &unrelated.sign(expected)));

        let mut bad = authority.sign(expected);
        bad.ed25519[0] ^= 1;
        assert!(!check(expected, &bad));
        let mut bad = authority.sign(expected);
        bad.ml_dsa_65[0] ^= 1;
        assert!(!check(expected, &bad));
    }
}

#[test]
fn work_profile_is_local_and_cannot_be_substituted_on_replay() {
    for case in cases() {
        let (local, blocks) = build(&case);
        let (claim, pin) = checkpoint(&case, &local);
        let bytes = serde_json::to_vec(&blocks[..16]).unwrap();
        let other = Local::new(case.control, 64 - case.precision, &case.address);
        assert_ne!(other.config_hash, local.config_hash);
        assert_ne!(other.study.chain, local.study.chain);
        assert_ne!(other.study.root, local.study.root);
        assert_eq!(verify(&other, &blocks), Err("envelope"));
        let tx = &blocks[9].transactions[1];
        let check = crate::tx_v3::verify_transaction_authorization_v3;
        assert!(check(tx, &local.binding).is_ok());
        assert!(check(tx, &other.binding).is_err());
        let mut changed = claim.clone();
        changed.payload.chain_id = other.study.chain.clone();
        let mut altered = pin.clone();
        altered.expected_payload = changed.payload.clone();
        assert!(read(&changed, &pin, None, &bytes[..], LIMIT).is_err());
        assert!(read(&changed, &altered, None, &bytes[..], LIMIT).is_err());
        let changed = Local::new(!case.control, case.precision, &case.address);
        assert_eq!(verify(&changed, &blocks), Err("envelope"));
        let address = pq_address_from_commitment_v1(&[0x76; 32]);
        let changed = Local::new(case.control, case.precision, &address);
        assert_ne!(changed.config_hash, local.config_hash);
        assert_eq!(verify(&changed, &blocks), Err("envelope"));
        assert!(config(22, &root(&local.opening), 2).is_none());
    }
}

#[test]
fn valid_signatures_cannot_replace_the_replayed_order_or_state() {
    let case = &cases()[1];
    let (local, blocks) = build(case);
    let bytes = serde_json::to_vec(&blocks[..16]).unwrap();
    let (claim, pin) = checkpoint(case, &local);
    let keys = Keys::new(49, 69);
    for reason in ["order", "view", "position"] {
        let mut bad = claim.clone();
        match reason {
            "order" => bad.payload.consensus_digest = local.config_hash,
            "view" => bad.payload.monetary_digest = raw(&case.state),
            _ => bad.payload.position.blue_score += 1,
        }
        bad.signature = keys.sign(&preimage(&bad.payload, &bad.signer).unwrap());
        let mut altered = pin.clone();
        altered.expected_payload = bad.payload.clone();
        let token = read(&bad, &altered, None, &bytes[..], LIMIT).unwrap();
        let prefix: Vec<BlockEnvelopeV3> = serde_json::from_slice(token.bytes()).unwrap();
        let result = check_prefix(&local, &altered.expected_payload, &prefix);
        assert_eq!(result.unwrap_err(), reason);
    }
}

#[test]
fn valid_proofs_and_witness_roots_do_not_authorize_invalid_spends_or_state() {
    for case in cases() {
        let (local, blocks) = build(&case);
        for mutation in 0..3 {
            let mut rows = blocks.clone();
            let last = rows.last_mut().unwrap();
            let txs = &mut last.transactions;
            if mutation == 2 {
                last.header.state_root = "11".repeat(32);
            } else {
                let input = &mut txs[1].inputs[0];
                let mut sig = decode_hybrid_signature_v1(&input.signature).unwrap();
                if mutation == 0 {
                    sig.ed25519[0] ^= 1;
                } else {
                    sig.ml_dsa_65[0] ^= 1;
                }
                let encoded = encode_hybrid_signature_v1(&sig.ed25519, &sig.ml_dsa_65);
                input.signature = encoded.unwrap();
                last.header.merkle_root = witness_root(txs, &local.binding, BUDGET).unwrap();
            }
            last.hash = local.mine(&mut last.header);
            verify(&local, &rows).unwrap();
            let reason = if mutation == 2 { "state" } else { "spend" };
            let result = advance(&local, local.opening.clone(), &rows);
            assert_eq!(result.unwrap_err(), reason);
        }
    }
}

#[test]
#[ignore = "informational CPU timing, run serially in release mode"]
fn bench_mixed_fork_scoring() {
    use std::{hint::black_box, time::Instant};

    // One fixed authenticated graph, including both red blocks. Time only
    // the scoring step with map allocation and ordered-ID copying. Do not
    // use either benchmark result for acceptance or policy selection.
    let case = &cases()[1];
    let (local, blocks) = build(case);
    let expected = verify(&local, &blocks).unwrap();
    let study = &local.study;
    let mut headers = BTreeMap::from([(study.root.clone(), study.initial.clone())]);
    for block in &blocks {
        headers.insert(block.hash.clone(), block.header.clone());
    }
    let mut ordered: Vec<_> = headers.keys().cloned().collect();
    ordered.sort_by_key(|id| headers[id].height);
    let score = |scaled| {
        let credit = match scaled {
            true => scaled_work,
            false => candidate_work,
        };
        score_ordered(&study.root, &headers, ordered.clone(), K, credit).unwrap()
    };
    assert_eq!(score(true), expected);
    black_box(score(false));
    let mut samples = [Vec::new(), Vec::new()];
    for round in 0..9 {
        for index in [round % 2, 1 - round % 2] {
            let start = Instant::now();
            for _ in 0..64 {
                black_box(score(black_box(index == 1)));
            }
            samples[index].push(start.elapsed().as_secs_f64() * 1e6 / 64.0);
        }
    }
    for (p, mut batch) in [0, 64].into_iter().zip(samples) {
        batch.sort_by(f64::total_cmp);
        println!(
            "BENCH fork-score p={p} median {:.2} us/32 blocks [{:.2}, {:.2}]",
            batch[4], batch[0], batch[8]
        );
    }
}

#[test]
#[ignore = "informational paired release measurements only"]
fn bench_paired_header_and_graph() {
    use std::{hint::black_box, time::Instant};

    let profiles = cases();
    let pair = [build(&profiles[1]), build(&profiles[3])];
    let expected = pair.each_ref().map(|(local, blocks)| {
        assert_eq!(local.precision, 64);
        assert_eq!(blocks.len(), 32);
        verify(local, blocks).unwrap()
    });
    let zone = std::env::var_os("PULSEHASH_POWERCAP_ZONE").map(std::path::PathBuf::from);
    let read = || -> Option<u64> {
        let path = zone.as_ref()?.join("energy_uj");
        std::fs::read_to_string(path).ok()?.trim().parse().ok()
    };
    let arch = std::env::consts::ARCH;
    println!("BENCH paired arch={arch} zone={zone:?} batches=40 precision=64");
    for graph in [false, true] {
        let (label, repeats, units) = if graph {
            ("graph32", 8, 8)
        } else {
            ("header", 128, 128 * 32)
        };
        let mut times = [Vec::new(), Vec::new()];
        let mut energy = [Vec::new(), Vec::new()];
        for round in 0..42 {
            for index in [round % 2, 1 - round % 2] {
                let (local, blocks) = &pair[index];
                let before = read();
                let start = Instant::now();
                for _ in 0..repeats {
                    if graph {
                        black_box(verify(local, black_box(blocks)).unwrap());
                    } else {
                        for block in blocks {
                            black_box(local.study.digest(black_box(&block.header)).unwrap());
                        }
                    }
                }
                let elapsed = start.elapsed().as_secs_f64();
                let after = read();
                if round < 2 {
                    continue;
                }
                times[index].push(elapsed * 1e9 / f64::from(units));
                if let Some((a, b)) = before.zip(after).filter(|(a, b)| b > a) {
                    energy[index].push((b - a) as f64 / f64::from(units));
                }
            }
        }
        for (index, name) in ["matrix", "shake24"].into_iter().enumerate() {
            let (local, blocks) = &pair[index];
            assert_eq!(verify(local, blocks).unwrap(), expected[index]);
            let t = &mut times[index];
            t.sort_by(f64::total_cmp);
            assert_eq!(t.len(), 40);
            let e = &mut energy[index];
            let uj = if e.len() == 40 {
                e.sort_by(f64::total_cmp);
                format!("{:.4}", (e[19] + e[20]) / 2.0)
            } else {
                "unavailable".to_owned()
            };
            let median = (t[19] + t[20]) / 2.0;
            println!(
                "BENCH paired {name} {label} ns median={median:.2} p95={:.2} zone_uj={uj}",
                t[37]
            );
        }
    }
}

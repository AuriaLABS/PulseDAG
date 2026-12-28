//! Cross-check the selected-only K=32 settlement fixture against the Rust
//! header, template, envelope and spend paths. No caller-supplied roles.

use super::*;
use crate::{
    block_envelope_v3::inspect_dormant_native_hybrid_witness_root_v3,
    gd08_ledger_v3::{replay_gd08_ledger_v3, Gd08PlacedBlockV3},
    native_ghostdag_policy_candidate_v3::preview_pulsehash_d8_template_study,
    pow::{canonical_pow_engine, PowEngine},
    pow_v3::v3_pow_preimage_bytes,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

const ELIGIBLE: DormantGd08OrdinaryHypothesisV3 = DormantGd08OrdinaryHypothesisV3::EligibleOnly;

// Recommit a changed body and solve a fresh proof so a negative test must
// reach the spend rule instead of failing at the header or witness root.
fn reseal(block: &mut BlockEnvelopeV3, profile: &CpuProfile, binding: &ChainBindingV3) {
    block.header.merkle_root = inspect_dormant_native_hybrid_witness_root_v3(
        &block.transactions,
        binding,
        DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS,
    )
    .unwrap();
    let bits = block.header.difficulty;
    for nonce in 0..4096 {
        block.header.nonce = nonce;
        let result = profile.evaluate_header(&block.header, bits).unwrap();
        if result.accepted {
            block.hash = result.block_hash;
            return;
        }
    }
    panic!("nonce budget exhausted")
}

#[test]
#[ignore = "requires Python K=32 settlement exchange"]
fn k32_zero_issuance_through_signed_spend() {
    let pins: Value = serde_json::from_str(include_str!(
        "../../../../../docs/fixtures/pulsehash_v1_1_k32_settlement.json"
    ))
    .unwrap();
    let source = std::env::var("PULSEDAG_K32_EXCHANGE").unwrap();
    let blocks: Vec<BlockEnvelopeV3> =
        serde_json::from_slice(&std::fs::read(source).unwrap()).unwrap();
    assert_eq!(blocks.len(), 7207);
    let mut transcript = Sha256::new();
    for b in &blocks {
        transcript.update(hex::decode(&b.hash).unwrap());
    }
    assert_eq!(pins["transcript"], hex::encode(transcript.finalize()));
    let chain = K32_SETTLEMENT_CHAIN;
    assert_eq!(pins["chain"], chain);
    let ns = pins["start"].as_u64().unwrap();
    let genesis = dormant_native_genesis_envelope_v3_ns(chain, ns).unwrap();
    let root = &genesis.hash;
    assert_eq!(pins["genesis"], *root);
    let binding =
        ChainBindingV3::new(chain, hex::decode(root).unwrap().try_into().unwrap()).unwrap();
    let profile = CpuProfile::new(chain).unwrap();
    let join = &blocks[40];
    assert_eq!(pins["join"], join.hash);
    let mut arms: Vec<_> = blocks[..40].iter().map(|b| b.header.clone()).collect();
    arms.reverse();
    let preview = |h: &BlockHeaderV3| {
        preview_pulsehash_d8_template_study(&profile, root, &genesis.header, &arms, h)
    };
    let mut draft = join.header.clone();
    draft.nonce = 0;
    draft.blue_score = 0;
    let job = preview(&draft).unwrap();
    assert_eq!(pins["selected"], job.selected_parent);
    assert_eq!(job.blue_score, 36);
    assert_eq!(job.expected_bits, join.header.difficulty);
    draft.parents.push(blocks[0].hash.clone());
    draft.parents.sort();
    assert!(preview(&draft)
        .err()
        .unwrap()
        .to_string()
        .contains("template budget"));

    let mut headers = arms.clone();
    headers.push(join.header.clone());
    let replay = |hs: &[BlockHeaderV3]| {
        derive_pulsehash_d8_ghostdag_study(&profile, root, &genesis.header, hs)
    };
    let trial = replay(&headers).unwrap();
    assert_eq!(trial.k_trial, 32);
    let meta = &trial.blocks[&join.hash];
    assert_eq!(meta.merge_blues.len(), 30);
    assert_eq!(meta.merge_reds.len(), 5);
    assert_eq!(meta.selected_parent.as_ref(), Some(&job.selected_parent));
    headers.reverse();
    assert_eq!(replay(&headers).unwrap(), trial);
    let foreign = dormant_native_genesis_envelope_v3_ns(chain, ns + 1).unwrap();
    assert!(
        derive_pulsehash_d8_ghostdag_study(&profile, &foreign.hash, &foreign.header, &headers)
            .unwrap_err()
            .to_string()
            .contains("settlement profile")
    );
    assert!(replay(&[draft])
        .unwrap_err()
        .to_string()
        .contains("parent limit"));
    // Count genesis and the proposed child in the 128-header budget.
    let limit: Vec<_> = blocks[..128].iter().map(|b| b.header.clone()).collect();
    let boundary = preview_pulsehash_d8_template_study(
        &profile,
        root,
        &genesis.header,
        &limit[..126],
        &limit[126],
    )
    .unwrap();
    assert_eq!(boundary.blue_score, limit[126].blue_score);
    assert_eq!(replay(&limit[..127]).unwrap().blocks.len(), 128);
    assert!(preview_pulsehash_d8_template_study(
        &profile,
        root,
        &genesis.header,
        &limit[..127],
        &limit[127]
    )
    .err()
    .unwrap()
    .to_string()
    .contains("template budget"));
    assert!(replay(&limit).unwrap_err().to_string().contains("budget"));

    let mut bodies = BTreeMap::from([(root.clone(), genesis.clone())]);
    for b in blocks[..41].iter().rev() {
        assert!(bodies.insert(b.hash.clone(), b.clone()).is_none());
    }
    let project = |input: &BTreeMap<BlockId, BlockEnvelopeV3>, policy| {
        inspect_pulsehash_d8_from_genesis(&binding, ns, &join.hash, input, policy)
    };
    assert!(
        project(&bodies, DormantGd08OrdinaryHypothesisV3::AllEnvelopes)
            .unwrap_err()
            .to_string()
            .contains("eligible-only")
    );
    let projection = project(&bodies, ELIGIBLE).unwrap();
    assert_eq!(pins["order"], projection.ordinary.order_digest);
    assert_eq!(projection.rewards.economic_score, 36);
    assert_eq!(pins["join_supply"], projection.rewards.issued_atoms);
    assert_eq!(
        projection.rewards.issued_atoms,
        projection.rewards.reserved_atoms
    );
    let mut red = Vec::new();
    for row in &projection.rewards.positions {
        if row.score.is_none() {
            assert_eq!((row.subsidy, row.fees, row.reserve), (0, 0, 0));
            assert!(row.settlement_txid.is_none() && row.economic_maturity_ns.is_none());
            red.push(row.block.clone());
        }
    }
    assert_eq!(pins["red"], serde_json::to_value(&red).unwrap());
    // A red body earns nothing but its proof must still be authenticated.
    let mut old = bodies[&red[0]].header.clone();
    let seed = v3_pow_preimage_bytes(&old, chain).unwrap();
    let prepared = profile.prepare(&old, old.difficulty).unwrap();
    let nonce = (0..4096)
        .find(|&n| {
            canonical_pow_engine()
                .evaluate_pre_pow_bytes_with_nonce(&seed, n, old.difficulty)
                .accepted
                && !prepared.meets_target(n)
        })
        .unwrap();
    old.nonce = nonce;
    let mut invalid = headers.clone();
    let slot = invalid
        .iter()
        .position(|h| h == &bodies[&red[0]].header)
        .unwrap();
    invalid[slot] = old;
    assert!(replay(&invalid).unwrap_err().to_string().contains("proof"));

    let mut missing = bodies.clone();
    let mut side = missing.remove(&red[0]).unwrap();
    assert!(project(&missing, ELIGIBLE)
        .unwrap_err()
        .to_string()
        .contains("missing parent"));
    side.transactions[0].outputs[0].amount = 1;
    missing.insert(side.hash.clone(), side);
    assert!(project(&missing, ELIGIBLE).is_err());

    // The general ledger must reproduce the same Python pins with no window limit:
    // the K=32 join through a full replay, then one selected child at a time.
    let order = zero_issuance_order(&binding, ns, &join.hash, &bodies).unwrap();
    let (mut ledger, positions) = replay_gd08_ledger_v3(&binding, &order, &bodies).unwrap();
    let reds: Vec<_> = positions
        .iter()
        .filter(|position| position.score.is_none())
        .map(|position| position.block.clone())
        .collect();
    assert_eq!(pins["red"], serde_json::to_value(&reds).unwrap());
    assert_eq!(pins["join_supply"], ledger.totals().issued);
    for b in &blocks[41..] {
        // A linear extension: every placed block is an ancestor.
        let next = Gd08PlacedBlockV3 {
            envelope: b,
            role: DormantGd08Role::Selected,
            in_past: &|_| true,
        };
        let (after, position) = ledger.apply(next).unwrap();
        ledger = after;
        ledger.require_state_root(&b.header).unwrap();
        let totals = ledger.totals();
        if totals.score >= 7200 {
            let edge = &pins["edges"][(totals.score - 7200) as usize];
            assert_eq!(edge["tip"], position.block);
            assert_eq!(edge["root"], ledger.state_root().unwrap());
            assert_eq!(edge["issued"], totals.issued);
            assert_eq!(edge["reserved"], totals.reserved);
            assert_eq!(edge["balance"], totals.balance);
            assert_eq!(edge["fees"], totals.fees);
        }
    }
    assert_eq!(ledger.totals().score, 7202);

    // The same 7,207 blocks through the incremental chain: proofs, K=32 coloring,
    // difficulty, order and accounting, with no replay window.
    let mut history = crate::gd08_chain_v3::Gd08ChainV3::new(&binding, &profile, &genesis).unwrap();
    for b in &blocks {
        history.accept(b).unwrap();
        let totals = history.ledger().unwrap().totals();
        if totals.score >= 7200 {
            let edge = &pins["edges"][(totals.score - 7200) as usize];
            assert_eq!(edge["tip"], history.index().selected_tip());
            assert_eq!(
                edge["root"],
                history.ledger().unwrap().state_root().unwrap()
            );
            assert_eq!(edge["issued"], totals.issued);
            assert_eq!(edge["reserved"], totals.reserved);
            assert_eq!(edge["balance"], totals.balance);
            assert_eq!(edge["fees"], totals.fees);
        }
    }
    let tail = history.index().order_tail(&join.hash).unwrap();
    let reds: Vec<_> = tail
        .iter()
        .filter(|(_, role)| *role == DormantGd08Role::MergeRed)
        .map(|(id, _)| (*id).to_owned())
        .collect();
    assert_eq!(pins["red"], serde_json::to_value(&reds).unwrap());
    assert_eq!(history.ledger().unwrap().totals().score, 7202);

    let mut view = start_first_maturity_study(&binding, ns, &join.hash, &bodies, ELIGIBLE).unwrap();
    // Independently validate the old-only nonces sent by the HTTP worker.
    for (block, nonce) in blocks[7205..].iter().zip([3, 5]) {
        let header = &block.header;
        let seed = v3_pow_preimage_bytes(header, chain).unwrap();
        assert!(
            canonical_pow_engine()
                .evaluate_pre_pow_bytes_with_nonce(&seed, nonce, header.difficulty)
                .accepted
        );
        assert!(!profile
            .prepare(header, header.difficulty)
            .unwrap()
            .meets_target(nonce));
    }
    let spend = blocks.last().unwrap();
    for b in &blocks[41..] {
        let next = view.boundary().score + 1;
        if next == 7201 {
            let mut early = b.clone();
            early.transactions.push(spend.transactions[1].clone());
            reseal(&mut early, &profile, &binding);
            let before = view.boundary().clone();
            assert!(view
                .append(&early)
                .unwrap_err()
                .to_string()
                .contains("missing or ineligible UTXO"));
            assert_eq!(&before, view.boundary());
            assert!(view.coins().is_empty());
        }
        if next == 7202 {
            // Damage each component of the canonical pqc1:ED:ML signature separately.
            for offset in [5, 5 + 128 + 1] {
                let mut bad = b.clone();
                let sig = &mut bad.transactions[1].inputs[0].signature;
                let replacement = if sig.as_bytes()[offset] == b'0' {
                    "1"
                } else {
                    "0"
                };
                sig.replace_range(offset..offset + 1, replacement);
                reseal(&mut bad, &profile, &binding);
                let before = view.boundary().clone();
                assert!(view
                    .append(&bad)
                    .unwrap_err()
                    .to_string()
                    .contains("hybrid signature does not verify"));
                assert_eq!(&before, view.boundary());
                assert_eq!(view.coins().len(), 1);
            }
        }
        view.append(b).unwrap();
        if next >= 7200 {
            assert_eq!(
                pins["edges"][(next - 7200) as usize],
                serde_json::to_value(view.boundary()).unwrap()
            );
        }
    }
    assert_eq!(view.boundary().score, 7202);
    assert_eq!(view.coins().len(), 2);
    assert_eq!(view.boundary().fees, 1);
}

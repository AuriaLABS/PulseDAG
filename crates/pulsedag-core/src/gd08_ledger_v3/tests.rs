use super::*;
use crate::{
    block_envelope_v3::inspect_dormant_native_hybrid_witness_root_v3,
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    header_v3::compute_block_hash_v3,
    native_gd08_order_kernel_v3::DormantGd08AnchorSlot,
    protocol::BLOCK_HEADER_VERSION_V3,
    reward_settlement_v3::build_dormant_hybrid_reward_claim_v3,
    spend_authorization_v3::tests::{key, spend_for, tamper, Key},
    types::Transaction,
};
use DormantGd08Role::{MergeBlue, MergeRed, Selected};

const CHAIN: &str = "pulsedag-gd08-ledger-test";
const NS: u64 = 1_800_000_000_000_000_001;
/// 1,200 economic seconds per position: a reward matures three positions later.
pub(crate) const FAST: [MonetaryCadenceSegment; 1] = [MonetaryCadenceSegment {
    activation_score: 0,
    target_interval_ns: 1_200_000_000_000,
}];

fn genesis() -> (BlockEnvelopeV3, ChainBindingV3) {
    let genesis = dormant_native_genesis_envelope_v3_ns(CHAIN, NS).unwrap();
    let hash = hex::decode(&genesis.hash).unwrap().try_into().unwrap();
    (genesis, ChainBindingV3::new(CHAIN, hash).unwrap())
}

/// Header proof and state root are the caller's duty and are not modelled here.
fn block(
    binding: &ChainBindingV3,
    parents: &[&BlockEnvelopeV3],
    miner: &Key,
    salt: u64,
    spends: Vec<Transaction>,
) -> BlockEnvelopeV3 {
    let height = 1 + parents.iter().map(|p| p.header.height).max().unwrap();
    let mut transactions =
        vec![build_dormant_hybrid_reward_claim_v3(&miner.address, height, binding).unwrap()];
    transactions.extend(spends);
    let mut ids: Vec<_> = parents.iter().map(|parent| parent.hash.clone()).collect();
    ids.sort();
    let header = BlockHeaderV3 {
        version: BLOCK_HEADER_VERSION_V3,
        parents: ids,
        timestamp_ns: NS + height,
        difficulty: 0x207f_ffff,
        nonce: salt,
        merkle_root: inspect_dormant_native_hybrid_witness_root_v3(
            &transactions,
            binding,
            BODY_BUDGET,
        )
        .unwrap(),
        state_root: "33".repeat(32),
        blue_score: height,
        height,
    };
    BlockEnvelopeV3 {
        chain_id: CHAIN.into(),
        hash: compute_block_hash_v3(&header, CHAIN).unwrap(),
        header,
        transactions,
    }
}

fn place<'a>(
    ledger: &Gd08LedgerV3<'a>,
    envelope: &BlockEnvelopeV3,
    role: DormantGd08Role,
    past: &[&BlockEnvelopeV3],
) -> Result<(Gd08LedgerV3<'a>, Gd08PositionV3), PulseError> {
    let in_past = |hash: &str| past.iter().any(|ancestor| ancestor.hash == hash);
    let next = Gd08PlacedBlockV3 {
        envelope,
        role,
        in_past: &in_past,
    };
    let applied = ledger.clone().apply(next);

    // In place, back and forward again. A refused block changes nothing.
    let (before, mut moving) = (complete(ledger), ledger.clone());
    if let Ok((_, change)) = moving.place(next) {
        let after = complete(&applied.as_ref().unwrap().0);
        assert_eq!(complete(&moving), after);
        let change = moving.swap(change);
        assert_eq!(complete(&moving), before);
        let change = moving.swap(change);
        assert_eq!(complete(&moving), after);
        let _ = moving.swap(change);
    } else {
        assert!(applied.is_err());
    }
    assert_eq!(complete(&moving), before);
    applied
}

/// Every field, provenance included.
pub(crate) fn complete(ledger: &Gd08LedgerV3<'_>) -> String {
    format!("{ledger:?}")
}

fn reward_of(envelope: &BlockEnvelopeV3, amount: u64) -> Utxo {
    Utxo {
        outpoint: settlement_outpoint_v3(CHAIN, &envelope.hash, &envelope.transactions[0].txid),
        address: envelope.transactions[0].outputs[0].address.clone(),
        amount,
        coinbase: true,
        height: envelope.header.height,
    }
}

pub(crate) fn rejected<T: std::fmt::Debug>(result: Result<T, PulseError>, reason: &str) {
    let error = result.unwrap_err().to_string();
    assert!(error.contains(reason), "expected {reason:?}, got {error}");
}

fn same(a: &Gd08LedgerV3<'_>, b: &Gd08LedgerV3<'_>) -> bool {
    a.totals == b.totals
        && a.state_root().unwrap() == b.state_root().unwrap()
        && *a.placed == *b.placed
        && a.pending.len() == b.pending.len()
        && a.pending
            .iter()
            .zip(b.pending.iter())
            .all(|(x, y)| x.0 == y.0 && x.1.outpoint == y.1.outpoint && x.1.amount == y.1.amount)
}

pub(crate) fn issue(score: u64) -> u64 {
    subsidy_atoms_for_score(score, &FAST).unwrap()
}

/// A linear chain of `n` empty blocks after genesis, all mined by `miner`.
struct Line<'a> {
    blocks: Vec<BlockEnvelopeV3>,
    ledgers: Vec<Gd08LedgerV3<'a>>,
}

fn line<'a>(binding: &'a ChainBindingV3, miner: &Key, n: usize) -> Line<'a> {
    let first = genesis().0;
    let mut ledgers =
        vec![Gd08LedgerV3::from_genesis_with_cadence(binding, &first, &FAST).unwrap()];
    let mut blocks = vec![first];
    for _ in 0..n {
        let next = block(binding, &[blocks.last().unwrap()], miner, 0, vec![]);
        let past: Vec<_> = blocks.iter().collect();
        let (ledger, _) = place(ledgers.last().unwrap(), &next, Selected, &past).unwrap();
        ledgers.push(ledger);
        blocks.push(next);
    }
    Line { blocks, ledgers }
}

#[test]
fn rewards_release_after_spends_and_carry_their_fees() {
    let (_, binding) = genesis();
    let alice = key(0x21);
    let line = line(&binding, &alice, 4);
    let past: Vec<_> = line.blocks.iter().collect();
    // Position 1 matures at the end of position 4, not before.
    assert!(line.ledgers[3].live().is_empty());
    let first = reward_of(&line.blocks[1], issue(1));
    assert_eq!(
        line.ledgers[4].live().keys().collect::<Vec<_>>(),
        [&first.outpoint]
    );
    let spend = spend_for(&first, &alice, 1, &binding, &binding);

    // The same spend one position earlier has known provenance but no live input.
    let early = block(&binding, &[past[3]], &alice, 1, vec![spend.clone()]);
    let (ledger, position) = place(&line.ledgers[3], &early, Selected, &past[..4]).unwrap();
    assert_eq!(
        position.skipped,
        [(spend.txid.clone(), Gd08SkipV3::UnavailableInput)]
    );
    assert_eq!(position.released, std::slice::from_ref(&first.outpoint));
    assert_eq!((position.fees, ledger.totals().fees), (0, 0));

    let paying = block(&binding, &[past[4]], &alice, 0, vec![spend.clone()]);
    let (mut ledger, position) = place(&line.ledgers[4], &paying, Selected, &past).unwrap();
    assert_eq!(position.accepted, std::slice::from_ref(&spend.txid));
    assert_eq!((position.score, position.fees), (Some(5), 1));
    assert_eq!(position.subsidy, issue(5));
    assert_eq!(ledger.totals().balance, issue(1) - 1 + issue(2));

    // The fee returns with that block's own reward, three positions later.
    let mut chain = line.blocks.clone();
    chain.push(paying.clone());
    for score in 6..=8 {
        let next = block(&binding, &[chain.last().unwrap()], &alice, 0, vec![]);
        let past: Vec<_> = chain.iter().collect();
        let (after, position) = place(&ledger, &next, Selected, &past).unwrap();
        assert_eq!(position.score, Some(score));
        (ledger, chain) = (after, [chain, vec![next]].concat());
    }
    let settled = reward_of(&paying, 0).outpoint;
    assert_eq!(ledger.live()[&settled].amount, issue(5) + 1);
    let totals = ledger.totals();
    assert_eq!(totals.issued, totals.balance + totals.reserved);
    assert_eq!(
        totals.issued,
        total_supply_atoms_for_score(8, &FAST).unwrap()
    );
}

#[test]
fn red_blocks_are_checked_but_never_settle() {
    let (_, binding) = genesis();
    let (alice, bob) = (key(0x21), key(0x42));
    let line = line(&binding, &alice, 4);
    let past: Vec<_> = line.blocks.iter().collect();
    let base = &line.ledgers[4];
    let coin = reward_of(&line.blocks[1], issue(1));
    let spend = spend_for(&coin, &alice, 1, &binding, &binding);
    let red = block(&binding, &[past[4]], &bob, 1, vec![spend.clone()]);
    let blue = block(&binding, &[past[4]], &alice, 2, vec![spend.clone()]);

    let (after_red, position) = place(base, &red, MergeRed, &past).unwrap();
    assert_eq!(after_red.totals(), base.totals());
    assert_eq!(after_red.state_root().unwrap(), base.state_root().unwrap());
    assert_eq!((position.score, position.subsidy), (None, 0));
    assert_eq!(
        position.skipped,
        [(spend.txid.clone(), Gd08SkipV3::RedPolicy)]
    );
    // The parallel eligible copy still settles, and is paid once.
    let (after_blue, position) = place(&after_red, &blue, MergeBlue, &past).unwrap();
    assert_eq!(position.accepted, std::slice::from_ref(&spend.txid));
    assert_eq!(after_blue.totals().fees, 1);
    assert_eq!(after_blue.totals().score, 5);

    // A red block's reward does not exist, so nothing can ever spend it.
    let stolen = spend_for(&reward_of(&red, issue(5)), &bob, 1, &binding, &binding);
    let tip = block(&binding, &[&red, &blue], &alice, 0, vec![stolen]);
    let seen = [past.clone(), vec![&red, &blue]].concat();
    rejected(
        place(&after_blue, &tip, Selected, &seen),
        "unknown input provenance",
    );
    // Red is not a way around authorization.
    for ed25519 in [true, false] {
        let forged = block(&binding, &[past[4]], &bob, 3, vec![tamper(&spend, ed25519)]);
        rejected(
            place(base, &forged, MergeRed, &past),
            "hybrid signature does not verify",
        );
    }
}

/// Rule 2: only a spend that settled in a block's own past may not be carried again.
#[test]
fn an_unsettled_spend_may_be_carried_again_until_it_settles() {
    let (_, binding) = genesis();
    let (alice, bob) = (key(0x21), key(0x42));
    let line = line(&binding, &alice, 4);
    let past: Vec<_> = line.blocks.iter().collect();
    let base = &line.ledgers[4];
    let coin = reward_of(&line.blocks[1], issue(1));
    let spend = spend_for(&coin, &alice, 1, &binding, &binding);
    let carry = |parents: &[&BlockEnvelopeV3], salt| {
        block(&binding, parents, &alice, salt, vec![spend.clone()])
    };
    let late = block(&binding, &[past[4]], &bob, 1, vec![spend.clone()]);
    let again = carry(&[&late], 0);
    let once_more = carry(&[&again], 0);
    let seen = |extra: &[&BlockEnvelopeV3]| {
        let mut all: Vec<BlockEnvelopeV3> = line.blocks.clone();
        all.extend(extra.iter().map(|block| (*block).clone()));
        all
    };
    let put = |ledger: &Gd08LedgerV3<'_>, next: &BlockEnvelopeV3, role, extra: &[&_]| {
        let all = seen(extra);
        let all: Vec<_> = all.iter().collect();
        place(ledger, next, role, &all).map(|(ledger, position)| (ledger.totals(), position))
    };

    // Red first: the repetition settles, and only then is the identity used up.
    let (red, _) = place(base, &late, MergeRed, &past).unwrap();
    let (totals, position) = put(&red, &again, Selected, &[&late]).unwrap();
    assert_eq!(position.accepted, std::slice::from_ref(&spend.txid));
    assert_eq!(totals.fees, 1);
    let all = seen(&[&late]);
    let (settled, _) = place(&red, &again, Selected, &all.iter().collect::<Vec<_>>()).unwrap();
    rejected(
        put(&settled, &once_more, Selected, &[&late, &again]),
        "duplicate transaction identity",
    );

    // Another order colors `late` blue. `again` was valid in its own view, so it stays
    // mergeable: its copy is skipped, and the skip does not free the identity.
    let (blue, position) = place(base, &late, MergeBlue, &past).unwrap();
    assert_eq!(position.accepted, std::slice::from_ref(&spend.txid));
    rejected(
        put(&blue, &again, Selected, &[&late]),
        "duplicate transaction identity",
    );
    for role in [MergeBlue, MergeRed] {
        let all = seen(&[&late]);
        let (merged, position) =
            place(&blue, &again, role, &all.iter().collect::<Vec<_>>()).unwrap();
        assert!(position.accepted.is_empty());
        assert_eq!(position.skipped.len(), 1);
        assert_eq!(merged.totals().fees, 1);
        rejected(
            put(&merged, &once_more, Selected, &[&late, &again]),
            "duplicate transaction identity",
        );
    }

    // An immature coin leaves the identity free as well.
    let young = reward_of(&line.blocks[4], issue(4));
    let early = spend_for(&young, &alice, 1, &binding, &binding);
    let first = block(&binding, &[past[4]], &alice, 0, vec![early.clone()]);
    let (mut ledger, position) = place(base, &first, Selected, &past).unwrap();
    assert_eq!(
        position.skipped,
        [(early.txid.clone(), Gd08SkipV3::UnavailableInput)]
    );
    let mut blocks = seen(&[&first]);
    for _ in 0..3 {
        let next = block(&binding, &[blocks.last().unwrap()], &alice, 0, vec![]);
        ledger = place(&ledger, &next, Selected, &blocks.iter().collect::<Vec<_>>())
            .unwrap()
            .0;
        blocks.push(next);
    }
    let next = block(
        &binding,
        &[blocks.last().unwrap()],
        &alice,
        0,
        vec![early.clone()],
    );
    let (_, position) =
        place(&ledger, &next, Selected, &blocks.iter().collect::<Vec<_>>()).unwrap();
    assert_eq!(position.accepted, [early.txid]);
}

/// Reward provenance follows ancestry, like any other output.
#[test]
fn a_parallel_blocks_reward_is_unknown_in_every_order() {
    let (_, binding) = genesis();
    let (alice, bob) = (key(0x21), key(0x42));
    let line = line(&binding, &alice, 1);
    let past: Vec<_> = line.blocks.iter().collect();
    let x = block(&binding, &[past[1]], &bob, 1, vec![]);
    let theft = spend_for(&reward_of(&x, issue(2)), &bob, 1, &binding, &binding);
    let y = block(&binding, &[past[1]], &alice, 2, vec![theft]);
    rejected(
        place(&line.ledgers[1], &y, MergeBlue, &past),
        "unknown input provenance",
    );
    let (after_x, _) = place(&line.ledgers[1], &x, MergeBlue, &past).unwrap();
    rejected(
        place(&after_x, &y, Selected, &past),
        "unknown input provenance",
    );
}

/// A block accepted in its own view must stay mergeable when the merged order pays a
/// reward it spends differently, or not at all. Only its spend is dropped.
#[test]
fn merged_spends_of_other_view_rewards_are_checked_and_skipped() {
    let (_, binding) = genesis();
    let (alice, bob) = (key(0x21), key(0x42));
    let line = line(&binding, &alice, 4);
    let past: Vec<_> = line.blocks.iter().collect();
    let base = &line.ledgers[4];
    let coin = reward_of(&line.blocks[1], issue(1));
    let [paid, rival] = [1, 2].map(|nonce| spend_for(&coin, &alice, nonce, &binding, &binding));

    // Side branch: `a` earns one fee, and `b` already spends that immature reward.
    let a = block(&binding, &[past[4]], &bob, 1, vec![paid]);
    let own = reward_of(&a, issue(5) + 1);
    let early = spend_for(&own, &bob, 1, &binding, &binding);
    let child = spend_for(
        &Utxo {
            outpoint: OutPoint {
                txid: early.txid.clone(),
                index: 0,
            },
            address: early.outputs[0].address.clone(),
            amount: early.outputs[0].amount,
            coinbase: false,
            height: 6,
        },
        &bob,
        1,
        &binding,
        &binding,
    );
    let see_a = [past.clone(), vec![&a]].concat();
    let b = block(&binding, &[&a], &bob, 2, vec![early.clone(), child.clone()]);
    let (own_a, _) = place(base, &a, Selected, &past).unwrap();
    let (_, position) = place(&own_a, &b, Selected, &see_a).unwrap();
    assert_eq!(position.skipped.len(), 2);

    // Main branch: a rival takes the coin, so `a` loses its fee, or everything if red.
    let main = block(&binding, &[past[4]], &alice, 3, vec![rival]);
    let (spine, _) = place(base, &main, Selected, &past).unwrap();
    for (role_a, role_b) in [
        (MergeBlue, MergeBlue),
        (MergeBlue, MergeRed),
        (MergeRed, MergeBlue),
        (MergeRed, MergeRed),
    ] {
        let (with_a, _) = place(&spine, &a, role_a, &past).unwrap();
        let (with_b, position) = place(&with_a, &b, role_b, &see_a).unwrap();
        assert_eq!((position.fees, position.skipped.len()), (0, 2));
        // It stays unsettled after the reward matures here with another amount.
        let mut late = with_a.clone();
        let mut seen = [past.clone(), vec![&main, &a]].concat();
        let mut tail: Vec<BlockEnvelopeV3> = Vec::new();
        for _ in 0..4 {
            let parents = tail.last().map_or(vec![&main, &a], |tip| vec![tip]);
            tail.push(block(&binding, &parents, &alice, 0, vec![]));
        }
        for next in &tail {
            (late, _) = place(&late, next, Selected, &seen).unwrap();
            seen.push(next);
        }
        assert_eq!(late.live().contains_key(&own.outpoint), role_a == MergeBlue);
        let (after, position) = place(&late, &b, role_b, &see_a).unwrap();
        assert!(position.accepted.is_empty());
        assert_eq!(
            after.live().contains_key(&own.outpoint),
            role_a == MergeBlue
        );

        // Nothing but the amount is excused, and a spine block gets no excuse.
        for ed25519 in [true, false] {
            let forged = block(&binding, &[&a], &bob, 3, vec![tamper(&early, ed25519)]);
            rejected(
                place(&with_a, &forged, role_b, &see_a),
                "hybrid signature does not verify",
            );
        }
        let stolen = block(
            &binding,
            &[&a],
            &alice,
            4,
            vec![spend_for(&own, &alice, 1, &binding, &binding)],
        );
        assert!(place(&with_a, &stolen, role_b, &see_a).is_err());
        rejected(
            place(&with_a, &b, role_b, &past),
            "unknown input provenance",
        );
        let reason = if role_a == MergeRed {
            "unknown input provenance"
        } else {
            "input/output/fee mismatch"
        };
        rejected(place(&with_a, &b, Selected, &see_a), reason);
        let (_, position) = place(
            &with_b,
            &block(&binding, &[&main, &b], &alice, 5, vec![]),
            Selected,
            &[],
        )
        .unwrap();
        assert!(position.skipped.is_empty());
    }
}

/// Extending the parent's ledger must equal a full replay on both sides of a
/// reorganization, and a refused block must not disturb the ledger it was tried on.
#[test]
fn incremental_ledgers_equal_full_replay_across_a_reorganization() {
    let (_, binding) = genesis();
    let (alice, bob) = (key(0x21), key(0x42));
    let line = line(&binding, &alice, 4);
    let past: Vec<_> = line.blocks.iter().collect();
    let base = &line.ledgers[4];
    let coin = reward_of(&line.blocks[1], issue(1));
    let [to_alice, rival] = [1, 2].map(|nonce| spend_for(&coin, &alice, nonce, &binding, &binding));
    let a = block(&binding, &[past[4]], &alice, 1, vec![to_alice.clone()]);
    let b = block(&binding, &[past[4]], &bob, 2, vec![rival.clone()]);

    let mut outcomes = Vec::new();
    // The spine block precedes its merged sibling, so its spend always wins.
    for (side, side_role, main, winner) in [
        (&b, MergeBlue, &a, &to_alice),
        (&a, MergeBlue, &b, &rival),
        (&b, MergeRed, &a, &to_alice),
    ] {
        let mut tip = block(&binding, &[&a, &b], &alice, 9, vec![]);
        let seen = [past.clone(), vec![&a, &b]].concat();
        // The spine is genesis, 1..4, `main`, tip. `side` is anchored at the tip.
        let (ledger, _) = place(base, main, Selected, &past).unwrap();
        let before = ledger.clone();
        rejected(
            place(&ledger, &tip, Selected, &seen),
            "order is not parent-ready",
        );
        rejected(
            place(&ledger, main, Selected, &past),
            "block is already placed",
        );
        assert!(same(&ledger, &before));
        let (ledger, merged) = place(&ledger, side, side_role, &past).unwrap();
        assert_eq!(merged.skipped.len(), 1);
        let (sealed, _) = place(&ledger, &tip, Selected, &seen).unwrap();
        tip.header.state_root = sealed.state_root().unwrap();
        tip.hash = compute_block_hash_v3(&tip.header, CHAIN).unwrap();
        let (sealed, _) = place(&ledger, &tip, Selected, &seen).unwrap();
        sealed.require_state_root(&tip.header).unwrap();
        rejected(
            sealed.require_state_root(&main.header),
            "state root mismatch",
        );

        let mut order: Vec<_> = past.iter().map(|b| (b.hash.clone(), Selected)).collect();
        order.extend([
            (main.hash.clone(), Selected),
            (side.hash.clone(), side_role),
            (tip.hash.clone(), Selected),
        ]);
        let spine: Vec<_> = order
            .iter()
            .filter(|(_, role)| *role == Selected)
            .map(|(id, _)| id.clone())
            .collect();
        let preview = DormantGd08OrderPreview {
            ordered: order.iter().map(|(id, _)| id.clone()).collect(),
            slots: order
                .iter()
                .map(|(id, role)| {
                    (
                        id.clone(),
                        DormantGd08AnchorSlot {
                            anchor: 0,
                            role: *role,
                        },
                    )
                })
                .collect(),
            selected_spine: spine,
            digest: String::new(),
            blue_count: 0,
            red_count: 0,
        };
        let mut bodies: BTreeMap<_, _> = past
            .iter()
            .copied()
            .chain([&a, &b, &tip])
            .map(|body| (body.hash.clone(), body.clone()))
            .collect();
        let (full, positions) = replay_with_cadence(&binding, &preview, &bodies, &FAST).unwrap();
        assert!(same(&full, &sealed));
        assert_eq!(positions.len(), 7);
        let paid: Vec<_> = positions.iter().flat_map(|p| p.accepted.clone()).collect();
        assert_eq!(paid, std::slice::from_ref(&winner.txid));
        outcomes.push((full.state_root().unwrap(), full.totals()));
        bodies.remove(&side.hash);
        rejected(
            replay_with_cadence(&binding, &preview, &bodies, &FAST),
            "order and bodies differ",
        );
    }
    assert_ne!(outcomes[0].0, outcomes[1].0);
    assert_eq!(outcomes[0].1.score, 7);
    assert_eq!(outcomes[2].1.score, 6);
}

#[test]
fn only_the_pinned_genesis_opens_a_ledger() {
    let (first, binding) = genesis();
    let next = block(&binding, &[&first], &key(0x21), 0, vec![]);
    rejected(
        Gd08LedgerV3::from_genesis(&binding, &next),
        "the first block must be genesis",
    );
    let foreign = dormant_native_genesis_envelope_v3_ns(CHAIN, NS + 1).unwrap();
    assert!(Gd08LedgerV3::from_genesis(&binding, &foreign).is_err());
    let ledger = Gd08LedgerV3::from_genesis(&binding, &first).unwrap();
    assert_eq!(ledger.totals(), Gd08TotalsV3::default());
    ledger.require_state_root(&first.header).unwrap();
}

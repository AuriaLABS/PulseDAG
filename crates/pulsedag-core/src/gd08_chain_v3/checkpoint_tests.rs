use super::{
    tests::{live_reward, open, seal, setup, view, K},
    *,
};
use crate::{
    gd08_ledger_v3::tests::{rejected, FAST},
    ghostdag_index_v3::tests::{random_parents, Rng},
    reward_settlement_v3::build_dormant_hybrid_reward_claim_v3,
    spend_authorization_v3::tests::{key, spend_for},
};

const MERGE: u64 = 5;
const FINALITY: u64 = 12;

fn resume<'a>(
    binding: &'a ChainBindingV3,
    profile: &'a CpuProfile,
    written: &[u8],
    later: Vec<BlockEnvelopeV3>,
) -> Result<Gd08ChainV3<'a>, PulseError> {
    Gd08ChainV3::resume_with(
        binding,
        profile,
        serde_json::from_slice(written).unwrap(),
        later,
        (K, &FAST),
        |index| index.set_depth(MERGE, FINALITY),
    )
}

/// Random merges with spends that are repeated, conflicting and late. One history keeps
/// everything, one forgets, one restarts from written checkpoints.
#[test]
fn a_history_continues_from_its_finality_point() {
    let (genesis, binding, profile) = setup();
    let alice = key(0x21);
    let (mut restarts, mut fees, mut refused, mut fewest) = (0, 0, 0, usize::MAX);
    for seed in 1..=2 {
        let mut rng = Rng(seed * 15_485_863);
        let limited = || {
            let mut chain = open(&binding, &profile, &genesis);
            chain.index.set_depth(MERGE, FINALITY);
            chain
        };
        let (mut full, mut short, mut restarted) = (limited(), limited(), limited());
        let mut ids = vec![genesis.hash.clone()];
        let mut blocks: Vec<BlockEnvelopeV3> = vec![genesis.clone()];
        let mut offers: Vec<Transaction> = Vec::new();
        for step in 0..56 {
            for coin in blocks[1..].iter().filter_map(|b| live_reward(&mut full, b)) {
                if offers.len() < 60 && rng.below(4) == 0 {
                    offers.push(spend_for(&coin, &alice, step, &binding, &binding));
                }
            }
            let parents = random_parents(full.index(), &ids, 5, &mut rng);
            let (mut height, mut time) = (0, 0);
            for parent in &parents {
                let header = full.index().header(parent).unwrap();
                height = height.max(header.height + 1);
                time = time.max(header.timestamp_ns + 1 + rng.below(900_000_000) as u64);
            }
            let claim =
                build_dormant_hybrid_reward_claim_v3(&alice.address, height, &binding).unwrap();
            let draft = full.compose(parents.clone(), time, claim, &offers);
            let same = short.compose(
                parents.clone(),
                time,
                build_dormant_hybrid_reward_claim_v3(&alice.address, height, &binding).unwrap(),
                &offers,
            );
            let draft = match (draft, same) {
                (Ok(draft), Ok(same)) => {
                    assert_eq!(draft.header, same.header);
                    draft
                }
                (Err(_), Err(_)) => {
                    refused += 1;
                    continue;
                }
                other => panic!("seed {seed} step {step}: {other:?}"),
            };
            let block = seal(&profile, draft);
            let receipt = full.accept(&block).unwrap();
            assert_eq!(short.accept(&block).unwrap(), receipt);
            assert_eq!(restarted.accept(&block).unwrap(), receipt);
            ids.push(block.hash.clone());
            blocks.push(block);

            if step % 6 != 5 {
                continue;
            }
            let Some(checkpoint) = restarted.checkpoint().unwrap() else {
                continue;
            };
            restarts += 1;
            short.forget_below_finality().unwrap();
            assert!(short.checkpoint().unwrap().is_none());
            assert_eq!(short.base.0, checkpoint.point());
            // The full history has the same checkpoint, whatever it kept.
            let written = serde_json::to_vec(&checkpoint).unwrap();
            let reference = full.checkpoint().unwrap().unwrap();
            assert_eq!(reference.digest().unwrap(), checkpoint.digest().unwrap());
            let later: Vec<_> = blocks
                .iter()
                .filter(|block| short.body(&block.hash).is_some())
                .cloned()
                .collect();
            fewest = fewest.min(later.len());
            restarted = resume(&binding, &profile, &written, later).unwrap();
            let expected = view(&mut full);
            for chain in [&mut short, &mut restarted] {
                let (tip, _, totals, root) = view(chain);
                assert_eq!(
                    (tip, totals, root),
                    (expected.0.clone(), expected.2, expected.3.clone())
                );
            }
        }
        fees += full.tip_totals.fees;
        assert!(short.bodies.len() < full.bodies.len());
    }
    assert!(
        restarts >= 10 && fees >= 15 && fewest <= 30,
        "{restarts} {fees} {refused} {fewest}"
    );
}

#[test]
fn a_changed_checkpoint_has_another_digest_or_is_refused() {
    let (genesis, binding, profile) = setup();
    let alice = key(0x21);
    let mut chain = open(&binding, &profile, &genesis);
    chain.index.set_depth(MERGE, FINALITY);
    assert!(chain.checkpoint().unwrap().is_none());
    let mut blocks = vec![genesis.clone()];
    for height in 1..=20 {
        let last = blocks.last().unwrap();
        let claim = build_dormant_hybrid_reward_claim_v3(&alice.address, height, &binding).unwrap();
        let (parent, time) = (last.hash.clone(), last.header.timestamp_ns + 500_000_000);
        let block = seal(
            &profile,
            chain.draft(vec![parent], time, vec![claim]).unwrap(),
        );
        chain.accept(&block).unwrap();
        blocks.push(block);
    }
    let checkpoint = chain.checkpoint().unwrap().unwrap();
    let digest = checkpoint.digest().unwrap();
    assert_eq!(checkpoint.point(), blocks[8].hash);
    let later = blocks[8..].to_vec();
    let honest = serde_json::to_value(&checkpoint).unwrap();
    let try_with = |change: &dyn Fn(&mut serde_json::Value), later: &[BlockEnvelopeV3]| {
        let mut value = honest.clone();
        change(&mut value);
        let written = serde_json::to_vec(&value).unwrap();
        let read: Gd08CheckpointV3 = serde_json::from_slice(&written).unwrap();
        (
            read.digest().unwrap(),
            resume(&binding, &profile, &written, later.to_vec()),
        )
    };
    let (same, resumed) = try_with(&|_| {}, &later);
    assert_eq!(same, digest);
    assert_eq!(resumed.unwrap().tip, chain.tip);

    // Rows that the state root, the conservation of supply or the blocks above cover.
    type Change<'c> = &'c dyn Fn(&mut serde_json::Value);
    let amount = |row: &mut serde_json::Value, by: i64| {
        *row = (row.as_i64().unwrap() + by).into();
    };
    let changes: [(Change<'_>, &str); 5] = [
        (
            &|v| amount(&mut v["ledger"]["live"][0]["amount"], 1),
            "balance",
        ),
        (
            &|v| amount(&mut v["ledger"]["pending"][0][1]["amount"], 1),
            "reserve",
        ),
        (
            &|v| amount(&mut v["ledger"]["totals"]["score"], 1),
            "conservation",
        ),
        (
            &|v| v["genesis_hash"] = "00".repeat(32).into(),
            "another chain",
        ),
        (
            &|v| v["blocks"][3]["header"]["nonce"] = 77.into(),
            "another ID",
        ),
    ];
    for (change, reason) in changes {
        let (other, resumed) = try_with(change, &later);
        assert_ne!(other, digest);
        rejected(resumed.map(|_| ()), reason);
    }
    // Two rewards that swap owners pass every local check. Only the digest shows it, or
    // later the first block above the point in which one of them matures.
    let (other, resumed) = try_with(
        &|v| v["ledger"]["pending"][0][1]["address"] = key(0x42).address.into(),
        &later,
    );
    assert_ne!(other, digest);
    rejected(resumed.map(|_| ()), "state root mismatch");
    let (_, resumed) = try_with(&|_| {}, &later[1..]);
    rejected(resumed.map(|_| ()), "all its bodies");
}

use super::*;
use crate::{
    gd08_ledger_v3::{
        replay_with_cadence,
        tests::{issue, rejected, FAST},
    },
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    ghostdag_index_v3::tests::{random_parents, Rng},
    native_gd08_order_kernel_v3::{order_from_evaluation, DormantGd08Role},
    native_ghostdag_policy_candidate_v3::{scaled_work, score_ordered},
    reward_settlement_v3::build_dormant_hybrid_reward_claim_v3,
    spend_authorization_v3::tests::{key, spend_for, tamper, Key},
    types::Utxo,
};

const NS: u64 = 1_800_000_000_000_000_001;
const K: usize = 3;

fn setup() -> (BlockEnvelopeV3, ChainBindingV3, CpuProfile) {
    let chain = "ac".repeat(32);
    let genesis = dormant_native_genesis_envelope_v3_ns(&chain, NS).unwrap();
    let hash = hex::decode(&genesis.hash).unwrap().try_into().unwrap();
    let profile = CpuProfile::new(&chain).unwrap();
    (genesis, ChainBindingV3::new(chain, hash).unwrap(), profile)
}

fn open<'a>(
    binding: &'a ChainBindingV3,
    profile: &'a CpuProfile,
    genesis: &BlockEnvelopeV3,
) -> Gd08ChainV3<'a> {
    Gd08ChainV3::with_parameters(binding, profile, genesis, K, &FAST).unwrap()
}

fn seal(profile: &CpuProfile, mut block: BlockEnvelopeV3) -> BlockEnvelopeV3 {
    let nonce = {
        let job = profile
            .prepare(&block.header, block.header.difficulty)
            .unwrap();
        (0..4_096).find(|nonce| job.meets_target(*nonce)).unwrap()
    };
    block.header.nonce = nonce;
    block.hash = compute_block_hash_v3(&block.header, &block.chain_id).unwrap();
    block
}

/// Draft and solve, but do not accept.
fn solved(
    chain: &mut Gd08ChainV3<'_>,
    parents: &[&str],
    miner: &Key,
    gap: u64,
    spends: Vec<Transaction>,
) -> BlockEnvelopeV3 {
    let parents: Vec<BlockId> = parents.iter().map(|id| (*id).to_owned()).collect();
    let (mut height, mut time) = (0, 0);
    for parent in &parents {
        let header = chain.index().header(parent).unwrap();
        height = height.max(header.height + 1);
        time = time.max(header.timestamp_ns + gap);
    }
    let mut transactions =
        vec![build_dormant_hybrid_reward_claim_v3(&miner.address, height, chain.binding).unwrap()];
    transactions.extend(spends);
    let draft = chain.draft(parents, time, transactions).unwrap();
    assert!(draft.hash.is_empty() && draft.header.nonce == 0);
    seal(chain.profile, draft)
}

/// Everything observable: tip, order size, monetary totals and root.
fn view(chain: &Gd08ChainV3<'_>) -> (String, usize, Gd08TotalsV3, String) {
    let ledger = chain.ledger().unwrap();
    assert_eq!(chain.tip, chain.index().selected_tip());
    (
        chain.tip.clone(),
        chain.index().len(),
        ledger.totals(),
        ledger.state_root().unwrap(),
    )
}

/// Compare with a complete replay that shares neither the index nor the tails.
fn check_against_replay(chain: &Gd08ChainV3<'_>, ids: &[BlockId]) {
    let ids: Vec<_> = ids
        .iter()
        .filter(|id| **id == chain.tip || chain.index().is_strict_ancestor(id, &chain.tip))
        .cloned()
        .collect();
    let headers = ids
        .iter()
        .map(|id| (id.clone(), chain.body(id).unwrap().header.clone()))
        .collect();
    let trial = score_ordered(&ids[0], &headers, ids.to_vec(), K, scaled_work).unwrap();
    let order = order_from_evaluation(
        chain.binding.chain_id(),
        &ids[0],
        &chain.tip,
        &headers,
        &trial,
    )
    .unwrap();
    let bodies = order
        .ordered
        .iter()
        .map(|id| (id.clone(), chain.body(id).unwrap().clone()))
        .collect();
    let (full, _) = replay_with_cadence(chain.binding, &order, &bodies, &FAST).unwrap();
    let ledger = chain.ledger().unwrap();
    assert_eq!(full.totals(), ledger.totals());
    assert_eq!(full.state_root().unwrap(), ledger.state_root().unwrap());
}

/// Random multi-parent histories with real proofs, spends and reorganizations.
#[test]
fn random_histories_match_a_full_replay_in_any_arrival_order() {
    let (genesis, binding, profile) = setup();
    let alice = key(0x21);
    let (mut reorganizations, mut fees, mut idle) = (0, 0, 0);
    for seed in 1..=3 {
        let mut rng = Rng(seed * 104_729);
        let mut chain = open(&binding, &profile, &genesis);
        let mut ids = vec![genesis.hash.clone()];
        let mut blocks = Vec::new();
        for step in 0..30 {
            let parents = random_parents(chain.index(), &ids, 7, &mut rng);
            let refs: Vec<_> = parents.iter().map(String::as_str).collect();
            // Offer a coin that is live at the tip. Its origin may be outside this
            // block's own past, and then no honest miner could include it.
            let origins: Vec<_> = blocks
                .iter()
                .map(|block: &BlockEnvelopeV3| {
                    let outpoint = crate::reward_settlement_v3::settlement_outpoint_v3(
                        binding.chain_id(),
                        &block.hash,
                        &block.transactions[0].txid,
                    );
                    (outpoint, block.hash.clone())
                })
                .collect();
            let offer = origins.iter().find_map(|(outpoint, origin)| {
                let coin = chain.ledger().unwrap().live().get(outpoint)?;
                parents
                    .iter()
                    .any(|parent| {
                        parent == origin || chain.index().is_strict_ancestor(origin, parent)
                    })
                    .then(|| coin.clone())
            });
            let spends: Vec<_> = offer
                .iter()
                .map(|coin| spend_for(coin, &alice, step, &binding, &binding))
                .collect();
            let gap = 1 + rng.below(900_000_000) as u64;
            // A coin's amount can depend on the branch, so a draft may be refused.
            let height = 1 + parents
                .iter()
                .map(|id| chain.index().header(id).unwrap().height)
                .max()
                .unwrap();
            let mut transactions =
                vec![
                    build_dormant_hybrid_reward_claim_v3(&alice.address, height, &binding).unwrap(),
                ];
            transactions.extend(spends);
            let time = gap
                + parents
                    .iter()
                    .map(|id| chain.index().header(id).unwrap().timestamp_ns)
                    .max()
                    .unwrap();
            let before = view(&chain);
            let block = match chain.draft(parents.clone(), time, transactions) {
                Ok(draft) => seal(&profile, draft),
                Err(_) => {
                    assert_eq!(view(&chain), before);
                    solved(&mut chain, &refs, &alice, gap, vec![])
                }
            };
            assert_eq!(view(&chain), before);
            let accepted = chain.accept(&block).unwrap();
            reorganizations += usize::from(accepted.reorganized);
            idle += usize::from(!accepted.selected);
            ids.push(block.hash.clone());
            blocks.push(block);
            if step % 10 == 4 {
                check_against_replay(&chain, &ids);
            }
        }
        check_against_replay(&chain, &ids);
        fees += chain.ledger().unwrap().totals().fees;

        // Deliver the same blocks in another parent-ready order.
        let mut other = open(&binding, &profile, &genesis);
        let mut waiting = blocks.clone();
        while !waiting.is_empty() {
            let ready: Vec<_> = (0..waiting.len())
                .filter(|&at| {
                    waiting[at]
                        .header
                        .parents
                        .iter()
                        .all(|parent| other.index().contains(parent))
                })
                .collect();
            other
                .accept(&waiting.remove(ready[rng.below(ready.len())]))
                .unwrap();
        }
        assert_eq!(view(&other), view(&chain));
    }
    // The cases must cover side blocks, branch switches and settled spends.
    assert!(
        reorganizations >= 3 && idle >= 10 && fees >= 3,
        "{reorganizations} {idle} {fees}"
    );
}

#[test]
fn a_refused_block_changes_nothing_and_the_chain_continues() {
    let (genesis, binding, profile) = setup();
    let (alice, bob) = (key(0x21), key(0x42));
    let mut chain = open(&binding, &profile, &genesis);
    let mut line = vec![genesis.clone()];
    for _ in 0..5 {
        let tip = line.last().unwrap().hash.clone();
        let next = solved(&mut chain, &[&tip], &alice, 500_000_000, vec![]);
        chain.accept(&next).unwrap();
        line.push(next);
    }
    let coin = chain
        .ledger()
        .unwrap()
        .live()
        .values()
        .next()
        .unwrap()
        .clone();
    assert_eq!(coin.amount, issue(1));
    let good = spend_for(&coin, &alice, 1, &binding, &binding);
    let tip = line[5].hash.clone();
    let side = line[4].hash.clone();
    let before = view(&chain);

    for parent in [&tip, &side] {
        let honest = solved(&mut chain, &[parent], &bob, 400_000_000, vec![good.clone()]);
        // A wrong root, solved again.
        let mut wrong_root = honest.clone();
        wrong_root.header.state_root = "44".repeat(32);
        let wrong_root = seal(&profile, wrong_root);
        rejected(chain.accept(&wrong_root), "state root mismatch");
        // A forged signature, committed and solved again.
        for ed25519 in [true, false] {
            let mut forged = honest.clone();
            forged.transactions[1] = tamper(&good, ed25519);
            forged.header.merkle_root = inspect_dormant_native_hybrid_witness_root_v3(
                &forged.transactions,
                &binding,
                DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS,
            )
            .unwrap();
            rejected(
                chain.accept(&seal(&profile, forged)),
                "hybrid signature does not verify",
            );
        }
        // A swapped body, a lying hash and an unknown parent.
        let mut swapped = honest.clone();
        swapped.transactions.pop();
        rejected(chain.accept(&swapped), "witness root mismatch");
        let mut lying = honest.clone();
        lying.hash = "55".repeat(32);
        rejected(chain.accept(&lying), "block hash mismatch");
        assert_eq!(view(&chain), before);
    }
    // Drafting a side block that would win must not move anything either.
    let _ = solved(&mut chain, &[&side], &bob, 1, vec![]);
    assert_eq!(view(&chain), before);
    rejected(chain.accept(&line[5]), "duplicate block");

    let next = solved(&mut chain, &[&tip], &alice, 500_000_000, vec![good]);
    let accepted = chain.accept(&next).unwrap();
    assert!(accepted.selected && !accepted.reorganized);
    assert_eq!(accepted.totals.fees, 1);
}

/// Two accepted branches must be joinable although one spends a reward that turns red.
#[test]
fn a_branch_that_spends_its_own_red_reward_can_still_be_merged() {
    let (genesis, binding, profile) = setup();
    let (alice, bob) = (key(0x21), key(0x42));
    let mut chain = open(&binding, &profile, &genesis);
    let mut ids = vec![genesis.hash.clone()];
    let mut add = |chain: &mut Gd08ChainV3<'_>, parents: &[&str], miner: &Key, spends| {
        let block = solved(chain, parents, miner, 500_000_000, spends);
        let accepted = chain.accept(&block).unwrap();
        ids.push(block.hash.clone());
        (block, accepted)
    };
    let (a, _) = add(&mut chain, &[&genesis.hash], &bob, vec![]);
    let reward = Utxo {
        outpoint: crate::reward_settlement_v3::settlement_outpoint_v3(
            binding.chain_id(),
            &a.hash,
            &a.transactions[0].txid,
        ),
        address: bob.address.clone(),
        amount: issue(1),
        coinbase: true,
        height: 1,
    };
    let early = spend_for(&reward, &bob, 1, &binding, &binding);
    let (b, _) = add(&mut chain, &[&a.hash], &bob, vec![early]);
    let mut main = genesis.hash.clone();
    for _ in 0..K + 3 {
        main = add(&mut chain, &[&main], &alice, vec![]).0.hash;
    }
    let (join, accepted) = add(&mut chain, &[&main, &b.hash], &alice, vec![]);
    assert!(accepted.selected && !accepted.reorganized);
    let roles: BTreeMap<_, _> = chain
        .index()
        .order_tail(&join.hash)
        .unwrap()
        .into_iter()
        .collect();
    assert_eq!(roles[a.hash.as_str()], DormantGd08Role::MergeRed);
    let (_, last) = add(&mut chain, &[&join.hash], &alice, vec![]);
    assert_eq!(last.totals.fees, 0);
    assert!(!chain
        .ledger()
        .unwrap()
        .live()
        .contains_key(&reward.outpoint));
    check_against_replay(&chain, &ids);
}

/// A reorganization deeper than the retained ledgers still equals a direct history.
#[test]
fn a_deep_reorganization_replays_to_the_same_state() {
    let (genesis, binding, profile) = setup();
    let (alice, bob) = (key(0x21), key(0x42));
    let grow = |chain: &mut Gd08ChainV3<'_>, miner: &Key, from: &str, n: usize| {
        let mut blocks = Vec::new();
        let mut tip = from.to_owned();
        for _ in 0..n {
            let block = solved(chain, &[&tip], miner, 500_000_000, vec![]);
            chain.accept(&block).unwrap();
            tip = block.hash.clone();
            blocks.push(block);
        }
        blocks
    };
    let depth = CHECKPOINT_INTERVAL + 10;
    let mut chain = open(&binding, &profile, &genesis);
    let first = grow(&mut chain, &alice, &genesis.hash, depth);
    assert_eq!(chain.checkpoints.len(), 1);

    let mut direct = open(&binding, &profile, &genesis);
    let rival = grow(&mut direct, &bob, &genesis.hash, depth + 1);
    // Every rival is checked in its own view although it does not lead yet.
    let mut switches = 0;
    for block in &rival {
        switches += usize::from(chain.accept(block).unwrap().reorganized);
    }
    assert!(switches >= 1);
    assert_eq!(chain.tip, rival[depth].hash);
    let (ours, theirs) = (chain.ledger().unwrap(), direct.ledger().unwrap());
    assert_eq!(ours.totals(), theirs.totals());
    assert_eq!(ours.state_root().unwrap(), theirs.state_root().unwrap());
    assert!(chain.index().contains(&first[depth - 1].hash));
}

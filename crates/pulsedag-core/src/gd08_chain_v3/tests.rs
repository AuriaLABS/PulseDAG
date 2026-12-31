use super::*;
use crate::{
    gd08_ledger_v3::{
        replay_with_cadence,
        tests::{complete, issue, rejected, FAST},
    },
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    ghostdag_index_v3::tests::{random_parents, Rng},
    native_gd08_order_kernel_v3::order_from_evaluation,
    native_ghostdag_policy_candidate_v3::{scaled_work, score_ordered},
    reward_settlement_v3::build_dormant_hybrid_reward_claim_v3,
    spend_authorization_v3::tests::{key, spend_for, tamper, Key},
    types::Utxo,
};

const NS: u64 = 1_800_000_000_000_000_001;
pub(super) const K: usize = 3;

pub(crate) fn setup() -> (BlockEnvelopeV3, ChainBindingV3, CpuProfile) {
    let chain = "ac".repeat(32);
    let genesis = dormant_native_genesis_envelope_v3_ns(&chain, NS).unwrap();
    let hash = hex::decode(&genesis.hash).unwrap().try_into().unwrap();
    let profile = CpuProfile::new(&chain).unwrap();
    (genesis, ChainBindingV3::new(chain, hash).unwrap(), profile)
}

pub(crate) fn open<'a>(
    binding: &'a ChainBindingV3,
    profile: &'a CpuProfile,
    genesis: &BlockEnvelopeV3,
) -> Gd08ChainV3<'a> {
    Gd08ChainV3::with_parameters(binding, profile, genesis, K, &FAST).unwrap()
}

pub(super) fn seal(profile: &CpuProfile, mut block: BlockEnvelopeV3) -> BlockEnvelopeV3 {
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
pub(crate) fn solved(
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
pub(super) fn view(chain: &mut Gd08ChainV3<'_>) -> (String, usize, Gd08TotalsV3, String) {
    let (root, totals) = chain.tip_state().unwrap();
    let state = (root.clone(), totals);
    let ledger = chain.ledger().unwrap();
    assert_eq!(state, (ledger.state_root(), ledger.totals()));
    assert_eq!(chain.at, chain.tip);
    assert_eq!(chain.tip, chain.index().selected_tip());
    (chain.tip.clone(), chain.index().len(), state.1, state.0)
}

/// Compare with a complete replay that shares neither the index nor the tails.
fn check_against_replay(chain: &mut Gd08ChainV3<'_>, ids: &[BlockId]) {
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
    assert_eq!(complete(&full), complete(ledger));
    assert_eq!(full.totals(), ledger.totals());
    assert_eq!(full.state_root(), ledger.state_root());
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
                let coin = chain.ledger().unwrap().live().get(outpoint).cloned()?;
                parents
                    .iter()
                    .any(|parent| {
                        parent == origin || chain.index().is_strict_ancestor(origin, parent)
                    })
                    .then_some(coin)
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
            let before = view(&mut chain);
            let block = match chain.draft(parents.clone(), time, transactions) {
                Ok(draft) => seal(&profile, draft),
                Err(_) => {
                    assert_eq!(view(&mut chain), before);
                    solved(&mut chain, &refs, &alice, gap, vec![])
                }
            };
            assert_eq!(view(&mut chain), before);
            let accepted = chain.accept(&block).unwrap();
            reorganizations += usize::from(accepted.reorganized);
            idle += usize::from(!accepted.selected);
            ids.push(block.hash.clone());
            blocks.push(block);
            if step % 10 == 4 {
                check_against_replay(&mut chain, &ids);
            }
        }
        check_against_replay(&mut chain, &ids);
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
        assert_eq!(view(&mut other), view(&mut chain));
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
    // Fill the undo window before offering a block with a wrong state root.
    chain.max_retained = 5;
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
        .find(|coin| coin.amount == issue(1))
        .unwrap()
        .clone();
    let good = spend_for(&coin, &alice, 1, &binding, &binding);
    let tip = line[5].hash.clone();
    let side = line[4].hash.clone();
    let retained = chain.retained.clone();
    assert_eq!(retained.len(), chain.max_retained);
    let ledger = complete(chain.ledger().unwrap());
    let before = view(&mut chain);

    for parent in [&tip, &side] {
        let honest = solved(&mut chain, &[parent], &bob, 400_000_000, vec![good.clone()]);
        // A wrong root, solved again.
        let mut wrong_root = honest.clone();
        wrong_root.header.state_root = "44".repeat(32);
        let wrong_root = seal(&profile, wrong_root);
        rejected(chain.accept(&wrong_root), "state root mismatch");
        assert_eq!(chain.at, *parent);
        assert_eq!(complete(chain.ledger().unwrap()), ledger);
        assert_eq!(chain.retained, retained);
        assert_eq!(chain.changes.len(), retained.len());
        assert!(retained.iter().all(|id| chain.changes.contains_key(id)));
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
        assert_eq!(view(&mut chain), before);
    }
    // Drafting a side block that would win must not move anything either.
    let _ = solved(&mut chain, &[&side], &bob, 1, vec![]);
    assert_eq!(view(&mut chain), before);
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
    check_against_replay(&mut chain, &ids);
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
    let depth = 40;
    let mut chain = open(&binding, &profile, &genesis);
    // Deeper than the retained changes, so that going back needs a replay.
    chain.max_retained = 16;
    let first = grow(&mut chain, &alice, &genesis.hash, depth);
    assert_eq!((chain.changes.len(), chain.retained.len()), (16, 16));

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
    assert_eq!(complete(ours), complete(theirs));
    assert_eq!(ours.totals(), theirs.totals());
    assert_eq!(ours.state_root(), theirs.state_root());
    assert_eq!(chain.changes.len(), 16);
    assert!(chain.index().contains(&first[depth - 1].hash));
}

/// The reward of an accepted block, if it is live at the tip.
pub(crate) fn live_reward(chain: &mut Gd08ChainV3<'_>, block: &BlockEnvelopeV3) -> Option<Utxo> {
    let outpoint = crate::reward_settlement_v3::settlement_outpoint_v3(
        chain.binding.chain_id(),
        &block.hash,
        &block.transactions[0].txid,
    );
    chain.ledger().unwrap().live().get(&outpoint).cloned()
}

/// Random merges with a pool that is never cleaned: old, repeated and conflicting
/// spends stay on offer. A composed block must be valid, settle all it carries, and
/// leave out nothing that would have settled.
#[test]
fn composed_blocks_carry_exactly_the_spends_that_settle() {
    let (genesis, binding, profile) = setup();
    let alice = key(0x21);
    let (mut carried, mut refused, mut merges) = (0, 0, 0);
    for seed in 1..=3 {
        let mut rng = Rng(seed * 7_919);
        let mut chain = open(&binding, &profile, &genesis);
        let mut ids = vec![genesis.hash.clone()];
        let mut blocks: Vec<BlockEnvelopeV3> = Vec::new();
        let mut offers: Vec<Transaction> = Vec::new();
        for step in 0..30 {
            for coin in blocks.iter().filter_map(|b| live_reward(&mut chain, b)) {
                if offers.len() < 40 && rng.below(3) == 0 {
                    offers.push(spend_for(&coin, &alice, step, &binding, &binding));
                }
            }
            let parents = random_parents(chain.index(), &ids, 7, &mut rng);
            merges += usize::from(parents.len() > 1);
            let (mut height, mut time) = (0, 0);
            for parent in &parents {
                let header = chain.index().header(parent).unwrap();
                height = height.max(header.height + 1);
                time = time.max(header.timestamp_ns + 1 + rng.below(900_000_000) as u64);
            }
            let claim =
                build_dormant_hybrid_reward_claim_v3(&alice.address, height, &binding).unwrap();
            let before = view(&mut chain);
            let draft = chain
                .compose(parents.clone(), time, claim.clone(), &offers)
                .unwrap();
            assert_eq!(view(&mut chain), before);
            let spends = draft.transactions[1..].to_vec();
            carried += spends.len();
            let left_out: Vec<_> = offers
                .iter()
                .filter(|offer| spends.iter().all(|tx| tx.txid != offer.txid))
                .collect();
            for _ in 0..left_out.len().min(3) {
                refused += 1;
                // Adding it either spoils the block or changes nothing but the body.
                let mut more = draft.transactions.clone();
                more.push(left_out[rng.below(left_out.len())].clone());
                if let Ok(larger) = chain.draft(parents.clone(), time, more) {
                    assert_eq!(larger.header.state_root, draft.header.state_root);
                }
            }
            let block = seal(&profile, draft);
            let accepted = chain.accept(&block).unwrap();
            if accepted.selected {
                let live = chain.ledger().unwrap().live();
                for tx in &spends {
                    assert!(!live.contains_key(&tx.inputs[0].previous_output));
                    assert!(live.keys().any(|coin| coin.txid == tx.txid));
                }
            }
            ids.push(block.hash.clone());
            blocks.push(block);
        }
        check_against_replay(&mut chain, &ids);
    }
    assert!(
        carried >= 20 && refused >= 100 && merges >= 20,
        "{carried} {refused} {merges}"
    );
}

/// A late block cannot void the spends it carries: they settle in a later block.
#[test]
fn a_spend_carried_by_a_red_block_settles_later() {
    let (genesis, binding, profile) = setup();
    let (alice, bob) = (key(0x21), key(0x42));
    let mut chain = open(&binding, &profile, &genesis);
    let mut main: Vec<BlockEnvelopeV3> = Vec::new();
    let mut tip = genesis.hash.clone();
    let mut grow = |chain: &mut Gd08ChainV3<'_>, tip: &mut String, n: usize| {
        for _ in 0..n {
            let block = solved(chain, &[tip], &alice, 500_000_000, vec![]);
            chain.accept(&block).unwrap();
            *tip = block.hash.clone();
            main.push(block);
        }
        live_reward(chain, &main[0]).unwrap()
    };
    let coin = grow(&mut chain, &mut tip, 6);
    let first = spend_for(&coin, &alice, 1, &binding, &binding);
    let late = solved(&mut chain, &[&tip], &bob, 500_000_000, vec![first.clone()]);
    chain.accept(&late).unwrap();
    grow(&mut chain, &mut tip, K + 3);
    let join = solved(&mut chain, &[&tip, &late.hash], &alice, 500_000_000, vec![]);
    chain.accept(&join).unwrap();
    assert_eq!(chain.tip, join.hash);

    assert!(chain.ledger().unwrap().live().contains_key(&coin.outpoint));
    let compose = |chain: &mut Gd08ChainV3<'_>, tip: &BlockEnvelopeV3| {
        let height = tip.header.height + 1;
        let claim = build_dormant_hybrid_reward_claim_v3(&alice.address, height, &binding).unwrap();
        let time = tip.header.timestamp_ns + 1;
        let parents = vec![tip.hash.clone()];
        chain.compose(parents, time, claim, std::slice::from_ref(&first))
    };
    let next = compose(&mut chain, &join).unwrap();
    assert_eq!(next.transactions[1].txid, first.txid);
    let next = seal(&profile, next);
    chain.accept(&next).unwrap();
    assert!(!chain.ledger().unwrap().live().contains_key(&coin.outpoint));
    // Settled once, never again.
    assert_eq!(compose(&mut chain, &next).unwrap().transactions.len(), 1);
    let time = next.header.timestamp_ns + 1;
    let mut body = next.transactions.clone();
    body[0] =
        build_dormant_hybrid_reward_claim_v3(&alice.address, next.header.height + 1, &binding)
            .unwrap();
    rejected(
        chain.draft(vec![next.hash.clone()], time, body),
        "duplicate transaction identity",
    );
    let mut ids: Vec<_> = chain.bodies.keys().cloned().collect();
    ids.sort_by_key(|id| chain.bodies[id].header.height);
    check_against_replay(&mut chain, &ids);
}

#[test]
fn composed_blocks_stop_at_the_body_budget() {
    let (genesis, binding, profile) = setup();
    let alice = key(0x21);
    let mut chain = open(&binding, &profile, &genesis);
    let mut tip = genesis.hash.clone();
    let mut blocks = Vec::new();
    let budget = DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS;
    let cap = budget.max_transactions - 1;
    while blocks.len() < cap + 8 {
        let block = solved(&mut chain, &[&tip], &alice, 500_000_000, vec![]);
        chain.accept(&block).unwrap();
        tip = block.hash.clone();
        blocks.push(block);
    }
    let offers: Vec<_> = blocks
        .iter()
        .filter_map(|block| live_reward(&mut chain, block))
        .map(|coin| spend_for(&coin, &alice, 1, &binding, &binding))
        .collect();
    assert!(offers.len() > cap);
    let last = &blocks.last().unwrap().header;
    let claim =
        build_dormant_hybrid_reward_claim_v3(&alice.address, last.height + 1, &binding).unwrap();
    let draft = chain
        .compose(vec![tip], last.timestamp_ns + 1, claim, &offers)
        .unwrap();
    assert_eq!(draft.transactions.len(), budget.max_transactions);
    assert_eq!(
        chain.accept(&seal(&profile, draft)).unwrap().totals.fees,
        cap as u64
    );
}

/// After a partition, a node takes the other branch block by block. It must not go back
/// to its own tip after each of them.
#[test]
fn a_long_branch_is_taken_without_going_back_and_forth() {
    let (genesis, binding, profile) = setup();
    let mut ours = open(&binding, &profile, &genesis);
    let mut theirs = open(&binding, &profile, &genesis);
    let branch = |chain: &mut Gd08ChainV3<'_>, miner: &Key, length: usize| {
        let mut blocks: Vec<BlockEnvelopeV3> = Vec::new();
        for _ in 0..length {
            let parent = blocks.last().map_or(&genesis.hash, |block| &block.hash);
            let block = solved(
                chain,
                &[parent.clone().as_str()],
                miner,
                500_000_000,
                vec![],
            );
            chain.accept(&block).unwrap();
            blocks.push(block);
        }
        blocks
    };
    let own = branch(&mut ours, &key(0x21), 30);
    let other = branch(&mut theirs, &key(0x42), 33);
    let before = view(&mut ours);
    let forged = {
        let mut block = other[20].clone();
        block.header.state_root = "11".repeat(32);
        seal(&profile, block)
    };
    // Far less than the distance between both tips. Only the first block may replay.
    ours.max_retained = 34;
    for (count, block) in other.iter().enumerate() {
        if count == 20 {
            rejected(ours.accept(&forged), "state root");
            assert_eq!(ours.at, other[19].hash);
        }
        let receipt = ours.accept(block).unwrap();
        assert_eq!(ours.at, block.hash);
        // Readers still see the selected tip.
        let (root, totals) = ours.tip_state().unwrap();
        assert_eq!(receipt.totals, totals);
        // Equal lengths are decided by the lowest ID.
        if count < 29 {
            assert!(!receipt.selected);
            assert_eq!((&before.3, before.2), (root, totals));
        }
    }
    let tip = other.last().unwrap();
    let merged = [own.last().unwrap().hash.as_str(), &tip.hash];
    let join = solved(&mut ours, &merged, &key(0x21), 500_000_000, vec![]);
    ours.accept(&join).unwrap();
    let mut ids = vec![genesis.hash.clone()];
    ids.extend(own.iter().chain(&other).map(|block| block.hash.clone()));
    ids.push(join.hash);
    check_against_replay(&mut ours, &ids);
}

/// The proposed depth limits, which are off everywhere else.
#[test]
fn depth_limits_refuse_old_branches_at_no_cost_and_nothing_else() {
    let (genesis, binding, profile) = setup();
    let limited = |merge, finality| {
        let mut chain = open(&binding, &profile, &genesis);
        chain.index.limit_depth(merge, finality);
        chain
    };
    let grow = |chain: &mut Gd08ChainV3<'_>, from: &str, miner: &Key, length: usize| {
        let mut blocks: Vec<BlockEnvelopeV3> = Vec::new();
        for _ in 0..length {
            let parent = blocks.last().map_or(from, |block| &block.hash).to_owned();
            let block = solved(chain, &[&parent], miner, 500_000_000, vec![]);
            chain.accept(&block).unwrap();
            blocks.push(block);
        }
        blocks
    };
    let mut free = open(&binding, &profile, &genesis);
    let common = grow(&mut free, &genesis.hash, &key(0x21), 10);
    let fork = common[9].hash.clone();
    let ours = grow(&mut free, &fork, &key(0x21), 20);
    let theirs = grow(&mut free, &fork, &key(0x42), 25);

    // Finality 20: at our tip the point is the fork itself, so the branch still wins.
    let mut chain = limited(8, 20);
    for block in common.iter().chain(&ours) {
        chain.accept(block).unwrap();
    }
    for block in &theirs {
        chain.accept(block).unwrap();
    }
    assert_eq!(view(&mut chain), view(&mut free));

    // Finality 19: one block later nothing may leave below it, however much work it has.
    let mut chain = limited(8, 19);
    for block in common.iter().chain(&ours) {
        chain.accept(block).unwrap();
    }
    let before = view(&mut chain);
    rejected(chain.accept(&theirs[0]), "finality point");
    let old = solved(
        &mut free,
        &[&genesis.hash],
        &key(0x55),
        1_000_000_000,
        vec![],
    );
    rejected(chain.accept(&old), "finality point");
    assert_eq!(
        (chain.at.clone(), view(&mut chain)),
        (chain.tip.clone(), before)
    );

    // Merge depth 8: a parent may lie exactly that far below the selected one.
    let mut chain = limited(8, 100);
    for block in common.iter().chain(&ours).chain(&theirs[..14]) {
        chain.accept(block).unwrap();
    }
    let tip = &ours[19].hash;
    let near = solved(
        &mut chain,
        &[tip, &theirs[11].hash],
        &key(0x21),
        500_000_000,
        vec![],
    );
    chain.accept(&near).unwrap();
    let far = solved(
        &mut free,
        &[tip, &theirs[10].hash],
        &key(0x21),
        500_000_000,
        vec![],
    );
    rejected(chain.accept(&far), "merge depth");
}

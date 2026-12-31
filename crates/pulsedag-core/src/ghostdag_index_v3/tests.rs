use super::*;
use crate::{
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    native_gd08_order_kernel_v3::order_from_evaluation,
    native_ghostdag_policy_candidate_v3::{score_ordered, CandidateGhostdagEvaluation},
    protocol::BLOCK_HEADER_VERSION_V3,
};

const NS: u64 = 1_800_000_000_000_000_001;

/// Small deterministic generator; the seed is the test case.
pub(crate) struct Rng(pub u64);

impl Rng {
    pub(crate) fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }
}

pub(super) fn chain() -> String {
    "ac".repeat(32)
}

pub(super) fn genesis() -> BlockHeaderV3 {
    dormant_native_genesis_envelope_v3_ns(&chain(), NS)
        .unwrap()
        .header
}

pub(super) fn header(
    index: &GhostdagIndexV3,
    mut parents: Vec<BlockId>,
    timestamp_ns: u64,
) -> BlockHeaderV3 {
    parents.sort_unstable();
    let template = index.template(&parents, timestamp_ns).unwrap();
    BlockHeaderV3 {
        version: BLOCK_HEADER_VERSION_V3,
        parents,
        timestamp_ns,
        difficulty: template.expected_bits,
        nonce: timestamp_ns % 1_000_003,
        merkle_root: "22".repeat(32),
        state_root: "33".repeat(32),
        blue_score: template.blue_score,
        height: template.height,
    }
}

/// Pick an antichain of up to eight blocks among the most recent `width`.
pub(crate) fn random_parents(
    index: &GhostdagIndexV3,
    ids: &[BlockId],
    width: usize,
    rng: &mut Rng,
) -> Vec<BlockId> {
    let recent = &ids[ids.len().saturating_sub(width)..];
    let mut chosen: Vec<BlockId> = Vec::new();
    for _ in 0..1 + rng.below(12) {
        let id = &recent[rng.below(recent.len())];
        if chosen.len() < MAX_DIRECT_PARENTS_V3
            && chosen.iter().all(|other| {
                other != id
                    && !index.is_strict_ancestor(other, id)
                    && !index.is_strict_ancestor(id, other)
            })
        {
            chosen.push(id.clone());
        }
    }
    chosen
}

fn random_dag(seed: u64, k: usize, width: usize, size: usize) -> (GhostdagIndexV3, Vec<BlockId>) {
    let mut rng = Rng(seed);
    let mut index = GhostdagIndexV3::new(&chain(), &genesis(), k).unwrap();
    let mut ids = vec![index.selected_tip().to_owned()];
    while ids.len() < size {
        let parents = random_parents(&index, &ids, width, &mut rng);
        let latest = parents
            .iter()
            .map(|id| index.header(id).unwrap().timestamp_ns)
            .max()
            .unwrap();
        // Irregular gaps, faster than the target on average, keep the difficulty moving
        // above its floor. Work then differs between branches and the window matters.
        let time = latest + 1 + rng.below(800_000_000) as u64;
        let next = header(&index, parents, time);
        ids.push(index.insert_unsolved(&next).unwrap());
    }
    (index, ids)
}

fn reference(index: &GhostdagIndexV3, ids: &[BlockId]) -> CandidateGhostdagEvaluation {
    let headers = headers(index, ids);
    score_ordered(&ids[0], &headers, ids.to_vec(), index.k, scaled_work).unwrap()
}

fn headers(index: &GhostdagIndexV3, ids: &[BlockId]) -> BTreeMap<BlockId, BlockHeaderV3> {
    ids.iter()
        .map(|id| (id.clone(), index.header(id).unwrap().clone()))
        .collect()
}

/// The full order of `tip`, joined from the tails along its selected chain.
fn joined_order(index: &GhostdagIndexV3, tip: &str) -> Vec<(BlockId, DormantGd08Role)> {
    let mut chain = vec![tip];
    while let Some(parent) = index.selected_parent(chain[chain.len() - 1]) {
        chain.push(parent);
    }
    chain
        .into_iter()
        .rev()
        .flat_map(|id| index.order_tail(id).unwrap())
        .map(|(id, role)| (id.to_owned(), role))
        .collect()
}

#[test]
fn random_dags_match_the_full_replay_and_order_kernel() {
    let (mut reds, mut merged, mut bits, mut deepest) = (0, 0, BTreeSet::new(), 0);
    for (seed, k, width, size) in (1..=24).flat_map(|seed| {
        [
            // Narrow and long, to fill the difficulty window.
            (seed, 0, 2, 60),
            (seed, 1, 6, 60),
            (seed, 3, 12, 90),
            (seed, 5, 40, 90),
        ]
    }) {
        let (index, ids) = random_dag(seed * 7_919 + k as u64, k, width, size);
        let expected = reference(&index, &ids);
        for id in &ids {
            let (node, wanted) = (index.node(id).unwrap(), &expected.blocks[id]);
            assert_eq!(
                node.selected.map(|parent| index.nodes[parent].id.clone()),
                wanted.selected_parent
            );
            assert_eq!(node.blue_score, wanted.blue_score);
            assert_eq!(node.blue_work, wanted.blue_work);
            let blues: Vec<_> = node
                .merge_blues
                .iter()
                .map(|blue| index.nodes[*blue].id.clone())
                .collect();
            assert_eq!(blues, wanted.merge_blues);
            let red: BTreeSet<_> = node
                .merge_order
                .iter()
                .filter(|(_, role)| *role == DormantGd08Role::MergeRed)
                .map(|(red, _)| index.nodes[*red].id.clone())
                .collect();
            assert_eq!(red, wanted.merge_reds.iter().cloned().collect());
            reds += red.len();
            merged += node.merge_order.len();
            // GD-07: the selected parent and up to 19 earlier selected ancestors, with
            // their scores, taken from the reference evaluation and not from the index.
            let mut window = Vec::new();
            let mut ancestor = wanted.selected_parent.as_ref();
            while let Some(id) = ancestor.filter(|_| window.len() < 20) {
                let header = index.header(id).unwrap();
                window.push(V3BlueRetargetSample {
                    blue_score: expected.blocks[id].blue_score,
                    ..header.into()
                });
                ancestor = expected.blocks[id].selected_parent.as_ref();
            }
            if !window.is_empty() {
                let decision =
                    expected_difficulty_for_pulsehash_d8_blue_window_ns(&window).unwrap();
                assert_eq!(node.header.difficulty, decision.expected_bits);
            }
            deepest = deepest.max(node.header.height);
            bits.insert(node.header.difficulty);
        }
        let headers = headers(&index, &ids);
        for tip in [index.selected_tip().to_owned(), ids[size - 1].clone()] {
            // The kernel requires exactly the inclusive past of its tip.
            let reachable: Vec<_> = ids
                .iter()
                .filter(|id| **id == tip || index.is_strict_ancestor(id, &tip))
                .cloned()
                .collect();
            let trial = reference(&index, &reachable);
            let kernel = order_from_evaluation(&chain(), &ids[0], &tip, &headers, &trial).unwrap();
            let kernel: Vec<_> = kernel
                .ordered
                .iter()
                .map(|id| (id.clone(), kernel.slots[id].role))
                .collect();
            assert_eq!(joined_order(&index, &tip), kernel);
        }
    }
    // The cases must actually exercise both colors and moving difficulty.
    assert!(reds > 500 && merged - reds > 500 && bits.len() > 50 && deepest > 25);
}

#[test]
fn ancestry_matches_the_transitive_closure() {
    let (index, ids) = random_dag(0x5eed, 3, 10, 80);
    let mut past: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for id in &ids {
        let mut all = BTreeSet::new();
        for parent in &index.header(id).unwrap().parents {
            all.extend(past[parent.as_str()].iter().copied());
            all.insert(parent.as_str());
        }
        past.insert(id, all);
    }
    for a in &ids {
        for b in &ids {
            assert_eq!(
                index.is_strict_ancestor(a, b),
                past[b.as_str()].contains(a.as_str())
            );
        }
    }
    assert!(!index.is_strict_ancestor("unknown", &ids[3]));
    assert!(!index.is_strict_ancestor(&ids[3], "unknown"));
}

/// The selected tip and every entry are independent of arrival order.
#[test]
fn arrival_order_does_not_change_the_result() {
    let (index, ids) = random_dag(0xabc, 3, 12, 70);
    for seed in 1..=6 {
        let mut rng = Rng(seed);
        let mut other = GhostdagIndexV3::new(&chain(), &genesis(), 3).unwrap();
        let mut waiting: Vec<_> = ids[1..].to_vec();
        while !waiting.is_empty() {
            let ready: Vec<_> = (0..waiting.len())
                .filter(|&at| {
                    index
                        .header(&waiting[at])
                        .unwrap()
                        .parents
                        .iter()
                        .all(|parent| other.contains(parent))
                })
                .collect();
            let id = waiting.remove(ready[rng.below(ready.len())]);
            assert_eq!(
                other.insert_unsolved(index.header(&id).unwrap()).unwrap(),
                id
            );
            assert_eq!(other.order_tail(&id), index.order_tail(&id));
        }
        assert_eq!(other.selected_tip(), index.selected_tip());
    }
}

/// Far beyond the replays' limits, with constant local work per block.
#[test]
fn mining_parents_extend_the_selected_tip_and_merge_the_other_tips() {
    for (seed, width) in [(11, 4), (12, 9), (13, 20)] {
        let (mut index, ids) = random_dag(seed, GHOSTDAG_K_V3, width, 120);
        let childless = |index: &GhostdagIndexV3| -> BTreeSet<BlockId> {
            let parents: BTreeSet<_> = ids
                .iter()
                .flat_map(|id| index.header(id).unwrap().parents.clone())
                .collect();
            ids.iter()
                .filter(|id| !parents.contains(*id))
                .cloned()
                .collect()
        };
        let tips = |index: &GhostdagIndexV3| -> BTreeSet<BlockId> {
            index
                .tips
                .iter()
                .map(|tip| index.nodes[*tip].id.clone())
                .collect()
        };
        let open = childless(&index);
        assert_eq!(tips(&index), open);

        let best = index.selected_tip().to_owned();
        let latest = index.header(&best).unwrap().timestamp_ns;
        // A clock behind the selected tip is raised just past it.
        assert_eq!(index.mining_parents(1).unwrap().timestamp_ns, latest + 1);
        let plan = index.mining_parents(u64::MAX).unwrap();
        assert!(plan.parents.contains(&best));
        assert!(plan.parents.iter().all(|parent| open.contains(parent)));
        assert_eq!(plan.parents.len(), open.len().min(MAX_DIRECT_PARENTS_V3));
        let template = index.template(&plan.parents, plan.timestamp_ns).unwrap();
        assert_eq!(template.selected_parent, best);
        assert_eq!(template.height, plan.height);

        let next = header(&index, plan.parents.clone(), plan.timestamp_ns);
        let id = index.insert_unsolved(&next).unwrap();
        let mut after: BTreeSet<_> = open.clone();
        after.retain(|tip| !plan.parents.contains(tip));
        after.insert(id.clone());
        assert_eq!(tips(&index), after);
        index.undo_insert(&id, &best).unwrap();
        assert_eq!(tips(&index), open);
        assert_eq!(index.mining_parents(u64::MAX).unwrap(), plan);
    }
}

#[test]
fn history_has_no_length_limit() {
    let (index, ids) = random_dag(0x10_000, 3, 6, 3_000);
    assert_eq!(index.len(), 3_000);
    let order = joined_order(&index, index.selected_tip());
    let unique: BTreeSet<_> = order.iter().map(|(id, _)| id).collect();
    assert_eq!(unique.len(), order.len());
    assert!(order
        .iter()
        .all(|(id, _)| id == index.selected_tip()
            || index.is_strict_ancestor(id, index.selected_tip())));
    assert!(ids.contains(&order[order.len() - 1].0));
}

#[test]
fn invalid_headers_leave_the_index_unchanged() {
    let (mut index, ids) = random_dag(0x77, 3, 8, 30);
    let profile = CpuProfile::new(&chain()).unwrap();
    let tip = index.selected_tip().to_owned();
    let time = index.header(&tip).unwrap().timestamp_ns;
    let good = header(&index, vec![tip.clone()], time + 500_000_000);
    let parent = index.selected_parent(&tip).unwrap().to_owned();
    type Change = Box<dyn Fn(&mut BlockHeaderV3)>;
    let cases: Vec<(Change, &str)> = vec![
        (Box::new(|h| h.height += 1), "height mismatch"),
        (Box::new(|h| h.blue_score += 1), "blue score mismatch"),
        (
            Box::new(|h| h.difficulty -= 1),
            "unexpected difficulty bits",
        ),
        (Box::new(move |h| h.timestamp_ns = time), "timestamp"),
        (
            Box::new(|h| h.parents = vec!["99".repeat(32)]),
            "missing parent",
        ),
        (
            Box::new(move |h| {
                h.parents.push(parent.clone());
                h.parents.sort_unstable();
            }),
            "antichain",
        ),
    ];
    for (change, reason) in cases {
        let mut bad = good.clone();
        change(&mut bad);
        let error = index.insert(&profile, &bad).unwrap_err().to_string();
        assert!(error.contains(reason), "expected {reason:?}, got {error}");
    }
    let solved = |nonce: &u64| {
        let trial = BlockHeaderV3 {
            nonce: *nonce,
            ..good.clone()
        };
        profile
            .evaluate_header(&trial, good.difficulty)
            .unwrap()
            .accepted
    };
    let unsolved = BlockHeaderV3 {
        nonce: (0..512).find(|nonce| !solved(nonce)).unwrap(),
        ..good.clone()
    };
    assert!(index
        .insert(&profile, &unsolved)
        .unwrap_err()
        .to_string()
        .contains("proof exceeds"));
    assert_eq!((index.len(), index.selected_tip()), (30, tip.as_str()));

    let solved = BlockHeaderV3 {
        nonce: (0..512).find(solved).unwrap(),
        ..good
    };
    let id = index.insert(&profile, &solved).unwrap();
    assert_eq!(index.selected_tip(), id);
    assert!(index
        .insert(&profile, &solved)
        .unwrap_err()
        .to_string()
        .contains("duplicate block"));
    assert!(index.undo_insert(&ids[5], &ids[0]).is_err());
    index.undo_insert(&id, &tip).unwrap();
    assert_eq!((index.len(), index.selected_tip()), (30, tip.as_str()));
}

/// The settled chain and the noted fork are shortcuts. Compare them with a walk over the
/// plain selected chains, on branches that overtake each other.
#[test]
fn finality_agrees_with_its_definition() {
    let mut rng = Rng(0x5eed);
    let mut index = GhostdagIndexV3::new(&chain(), &genesis(), 3).unwrap();
    index.limit_depth(4, 12);
    let mut point = 0;
    let (mut refused, mut reorganized) = (0, 0);
    let mut branch = 0;
    for _ in 0..1_500 {
        // Mostly go on with one branch, sometimes start or pick up another.
        if rng.below(12) == 0 {
            branch = index.nodes.len() - 1 - rng.below(index.nodes.len().min(40));
        }
        let through = index.selected_chain(branch).any(|block| block == point);
        let parents = vec![index.nodes[branch].id.clone()];
        assert_eq!(index.avoids_finality(&parents), !through);
        if !through {
            refused += 1;
            branch = index.best;
            continue;
        }
        let time = index.nodes[branch].header.timestamp_ns + 1 + rng.below(900_000_000) as u64;
        let next = header(&index, parents, time);
        let before = index.best;
        let place = index.check_finality(branch).unwrap();
        index.insert_unsolved(&next).unwrap();
        index.note_newest(place);
        if rng.below(8) == 0 {
            let id = index.nodes.last().unwrap().id.clone();
            let best = index.nodes[before].id.clone();
            index.undo_insert(&id, &best).unwrap();
            continue;
        }
        branch = index.nodes.len() - 1;
        if index.best != before {
            reorganized += usize::from(index.nodes[branch].selected != Some(before));
            index.settle();
            let floor = index.nodes[index.best].blue_score.saturating_sub(12);
            let newest = index
                .selected_chain(index.best)
                .find(|block| index.nodes[*block].blue_score <= floor)
                .unwrap();
            // It never goes back.
            if index.nodes[newest].blue_score > index.nodes[point].blue_score {
                point = newest;
            }
        }
    }
    assert!(refused > 10 && reorganized > 10, "{refused} {reorganized}");
}

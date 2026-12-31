use super::{
    tests::{chain, genesis, header, random_parents, Rng},
    *,
};

const MERGE: u64 = 6;
const FINALITY: u64 = 14;

/// Everything that later blocks, miners and the ledger can ask about a block.
fn facts(index: &GhostdagIndexV3, id: &str) -> impl PartialEq + std::fmt::Debug {
    let node = index.node(id).unwrap();
    let tail = index.order_tail(id).unwrap();
    (
        node.header.clone(),
        node.blue_work,
        index.selected_parent(id).map(str::to_owned),
        tail.into_iter()
            .map(|(id, role)| (id.to_owned(), role))
            .collect::<Vec<_>>(),
    )
}

/// Offer the same random and hostile parents to the full index, to one that is cut again
/// and again, and to one that resumed from written blocks. All must answer alike.
#[test]
fn a_cut_index_answers_like_the_full_one() {
    let (mut cuts, mut refused, mut merges, mut beside, mut smallest) = (0, 0, 0, 0, usize::MAX);
    for (seed, k, width) in (1..=12).flat_map(|s| [(s, 0, 4), (s, 2, 9), (s, 5, 16)]) {
        let mut rng = Rng(seed * 6_700_417 + k as u64);
        let mut full = GhostdagIndexV3::new(&chain(), &genesis(), k).unwrap();
        full.limit_depth(MERGE, FINALITY);
        let mut cut = full.clone();
        let mut ids = vec![full.selected_tip().to_owned()];
        for step in 0..240 {
            // Mostly recent blocks, sometimes any block at all.
            let parents = if rng.below(4) == 0 {
                let mut some = vec![ids[rng.below(ids.len())].clone()];
                some.extend(random_parents(&full, &ids, width, &mut rng));
                some.sort_unstable();
                some.dedup();
                some.truncate(MAX_DIRECT_PARENTS_V3);
                some
            } else {
                random_parents(&full, &ids, width, &mut rng)
            };
            let time = parents
                .iter()
                .map(|id| full.header(id).unwrap().timestamp_ns)
                .max()
                .unwrap()
                + 1
                + rng.below(800_000_000) as u64;
            let expected = full.template(&parents, time);
            let accepted = expected
                .is_ok()
                .then(|| header(&full, parents.clone(), time))
                .and_then(|next| full.insert_unsolved(&next).ok().map(|id| (id, next)));
            let Some((id, next)) = accepted else {
                refused += 1;
                let fits = cut.template(&parents, time).is_ok_and(|template| {
                    let selected = cut.by_id[&template.selected_parent];
                    cut.check_finality(selected).is_ok()
                });
                assert!(!fits, "seed {seed} step {step}: {expected:?}");
                continue;
            };
            assert_eq!(cut.template(&parents, time).unwrap(), expected.unwrap());
            assert_eq!(cut.insert_unsolved(&next).unwrap(), id);
            assert_eq!(facts(&full, &id), facts(&cut, &id));
            merges += usize::from(parents.len() > 1);
            assert_eq!(full.selected_tip(), cut.selected_tip());
            full.settle();
            cut.settle();
            assert_eq!(full.finality_point(), cut.finality_point());
            ids.push(id);
            assert_eq!(
                full.mining_parents(0).unwrap(),
                cut.mining_parents(0).unwrap()
            );

            if step % 9 == 8 && full.header(full.finality_point()).unwrap().height > 0 {
                cuts += 1;
                cut = cut.cut();
                let point = cut.finality_point().to_owned();
                let blocks = cut.cut_blocks();
                beside += blocks.iter().filter(|b| !b.is_below()).count() - 1;
                smallest = smallest.min(cut.len());
                // Write it, start from it and add the blocks above the point again.
                let blocks: Vec<CutBlockV3> =
                    serde_json::from_slice(&serde_json::to_vec(&blocks).unwrap()).unwrap();
                let mut resumed = GhostdagIndexV3::resume(&chain(), k, &blocks, &point).unwrap();
                resumed.depth.merge = MERGE;
                resumed.depth.finality = FINALITY;
                for id in ids.iter().filter(|id| cut.keeps_body(id) && **id != point) {
                    match blocks.iter().find(|block| block.id == *id) {
                        Some(block) => resumed.push_cut(block).unwrap(),
                        None => {
                            resumed.insert_unsolved(cut.header(id).unwrap()).unwrap();
                        }
                    }
                    if resumed.followers().contains(&resumed.by_id[id]) {
                        assert_eq!(facts(&resumed, id), facts(&full, id));
                    }
                }
                resumed.settle();
                assert_eq!(resumed.selected_tip(), full.selected_tip());
                assert_eq!(resumed.finality_point(), point);
                assert!(resumed.cut_blocks() == blocks && full.cut().cut_blocks() == blocks);
                cut = resumed;
            }
        }
        assert!(cut.len() < full.len(), "{k} {} {}", cut.len(), full.len());
    }
    assert!(
        cuts >= 200 && refused >= 300 && merges >= 1_000 && beside >= 50 && smallest <= 40,
        "{cuts} {refused} {merges} {beside} {smallest}"
    );
}

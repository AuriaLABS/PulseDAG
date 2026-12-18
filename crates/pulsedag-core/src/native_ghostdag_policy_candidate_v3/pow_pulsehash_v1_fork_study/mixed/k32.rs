//! Header-only comparison of K against two deep arms and eight shorter arms.
//! No changes to the K=3 study verifier, its 32-header budget or any live path.

use super::*;

const TRIAL_K: usize = 32;
const MAX_PARENTS: usize = 8;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Vectors {
    chain: String,
    genesis: String,
    cases: [Fork; 4],
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Fork {
    width: usize,
    depth: u64,
    selected: String,
    tip: String,
    blue_merges: usize,
    red_merges: usize,
    score: u64,
    work: String,
    order: String,
    transcript: String,
}

fn profile() -> Study {
    let mut bytes = b"PulseDAG/PulseHash/k-boundary/v1".to_vec();
    bytes.extend(study_config(TRIAL_K as u32).unwrap());
    bytes.extend(Sha256::digest(D8_RULES.replace("\r\n", "\n").as_bytes()));
    bytes.extend([64, MAX_PARENTS as u8]);
    Study::with_config(false, &bytes)
}

fn solve(study: &Study, header: &mut BlockHeaderV3) -> String {
    let target = target_from_bits(header.difficulty);
    for nonce in 0..1024 {
        header.nonce = nonce;
        if compare_pow_hash_to_target(&study.digest(header).unwrap(), &target) {
            return compute_block_hash_v3(header, &study.chain).unwrap();
        }
    }
    panic!("nonce budget exhausted")
}

fn build(study: &Study, width: usize, depth: u64, score: u64) -> Vec<BlockHeaderV3> {
    let mut input = Vec::new();
    let mut tips = Vec::new();
    for lane in 1..=width {
        let mut parent = study.root.clone();
        for height in 1..=depth {
            let mut h = study.initial.clone();
            h.parents = vec![parent];
            h.height = height;
            h.blue_score = height;
            h.timestamp_ns = START + height * TICK;
            h.merkle_root = hex::encode([lane as u8; 32]);
            parent = solve(study, &mut h);
            input.push(h);
        }
        tips.push(parent);
    }
    tips.sort();
    let mut join = study.initial.clone();
    join.parents = tips;
    join.height = depth + 1;
    join.blue_score = score;
    join.timestamp_ns = START + join.height * TICK;
    join.merkle_root = hex::encode([0; 32]);
    solve(study, &mut join);
    input.push(join);
    input
}

// Verify the fixed 500 ms fork recipe before using the private scoring kernel.
// Every window, including those on side arms, must retain the genesis target.
fn replay(
    study: &Study,
    input: &[BlockHeaderV3],
) -> Result<(CandidateBlockMetadata, String), &'static str> {
    if input.is_empty() || input.len() >= MAX_DORMANT_V3_DAG_HEADERS {
        return Err("budget");
    }
    let mut headers = BTreeMap::from([(study.root.clone(), study.initial.clone())]);
    for h in input {
        if h.parents.is_empty() || h.parents.len() > MAX_PARENTS {
            return Err("parents");
        }
        if !compare_pow_hash_to_target(&study.digest(h)?, &target_from_bits(h.difficulty)) {
            return Err("proof");
        }
        let id = compute_block_hash_v3(h, &study.chain).map_err(|_| "hash")?;
        if headers.insert(id, h.clone()).is_some() {
            return Err("duplicate");
        }
    }
    let mut keys = Vec::new();
    for (id, h) in &headers {
        for p in &h.parents {
            let parent = headers.get(p).ok_or("missing")?;
            if parent.height.checked_add(1) != Some(h.height)
                || parent.timestamp_ns.checked_add(TICK) != Some(h.timestamp_ns)
            {
                return Err("position");
            }
        }
        keys.push((h.height, id.clone()));
    }
    keys.sort_unstable();
    let tip = keys.last().unwrap().1.clone();
    let topo = keys.into_iter().map(|(_, id)| id).collect();
    let graph =
        score_ordered(&study.root, &headers, topo, TRIAL_K, scaled_work).map_err(|_| "score")?;
    for (id, meta) in &graph.blocks {
        if id == &study.root {
            continue;
        }
        let mut samples = Vec::new();
        let mut cursor = meta.selected_parent.as_ref();
        while let Some(p) = cursor {
            let parent = &headers[p];
            samples.push(V3RetargetSample {
                timestamp_ns: parent.timestamp_ns,
                bits: parent.difficulty,
            });
            if samples.len() == PRODUCTION_V3_RETARGET_WINDOW {
                break;
            }
            cursor = graph.blocks[p].selected_parent.as_ref();
        }
        let expected =
            expected_difficulty_for_pulsehash_d8_window_ns(&samples).map_err(|_| "window")?;
        if headers[id].difficulty != expected.expected_bits {
            return Err("bits");
        }
    }
    let order = order_replayed_study(&study.chain, &study.root, &tip, &headers, &graph)
        .map_err(|_| "order")?;
    Ok((graph.blocks[&tip].clone(), order.digest))
}

#[test]
fn d8_k32_matches_independent_header_and_order_vectors() {
    let vectors: Vectors = serde_json::from_str(include_str!(
        "../../../../../../docs/fixtures/pulsehash_v1_1_k32_d8.json"
    ))
    .unwrap();
    let study = profile();
    assert_eq!(study.chain, vectors.chain);
    assert_eq!(study.root, vectors.genesis);
    let shapes = [(2, 31, 63), (2, 32, 65), (2, 33, 34), (8, 5, 36)];
    for (case, shape) in vectors.cases.iter().zip(shapes) {
        assert_eq!((case.width, case.depth, case.score), shape);
        let mut input = build(&study, shape.0, shape.1, shape.2);
        let mut transcript = Sha256::new();
        for h in &input {
            transcript.update(raw(&compute_block_hash_v3(h, &study.chain).unwrap()));
            transcript.update(study.digest(h).unwrap());
        }
        assert_eq!(hex::encode(transcript.finalize()), case.transcript);
        assert_eq!(
            compute_block_hash_v3(input.last().unwrap(), &study.chain).unwrap(),
            case.tip
        );
        let (meta, order) = replay(&study, &input).unwrap();
        assert_eq!(meta.selected_parent.as_ref(), Some(&case.selected));
        assert_eq!(meta.blue_score, case.score);
        assert_eq!(meta.blue_work.decimal(), case.work);
        assert_eq!(meta.merge_blues.len(), case.blue_merges);
        assert_eq!(meta.merge_reds.len(), case.red_merges);
        assert_eq!(order, case.order);
        input.reverse();
        assert_eq!(replay(&study, &input).unwrap(), (meta, order));
    }
}

#[test]
fn d8_k32_checks_red_proof_score_target_ancestry_and_parent_limit() {
    let study = profile();
    let input = build(&study, 2, 33, 34);
    let (meta, _) = replay(&study, &input).unwrap();
    let red = &meta.merge_reds[0];
    let index = input
        .iter()
        .position(|h| compute_block_hash_v3(h, &study.chain).unwrap() == *red)
        .unwrap();
    let mut broken = input.clone();
    let h = &mut broken[index];
    let target = target_from_bits(h.difficulty);
    h.nonce = (0..1024)
        .find(|n| {
            let mut changed = h.clone();
            changed.nonce = *n;
            !compare_pow_hash_to_target(&study.digest(&changed).unwrap(), &target)
        })
        .unwrap();
    assert_eq!(replay(&study, &broken).unwrap_err(), "proof");
    broken.remove(index);
    assert_eq!(replay(&study, &broken).unwrap_err(), "missing");
    let mut broken = input.clone();
    let join = broken.last_mut().unwrap();
    join.blue_score += 1;
    solve(&study, join);
    assert_eq!(replay(&study, &broken).unwrap_err(), "score");
    let mut broken = input;
    let join = broken.last_mut().unwrap();
    join.difficulty -= 1;
    solve(&study, join);
    assert_eq!(replay(&study, &broken).unwrap_err(), "bits");
    let wide = build(&study, MAX_PARENTS + 1, 1, 10);
    assert_eq!(replay(&study, &wide).unwrap_err(), "parents");
}

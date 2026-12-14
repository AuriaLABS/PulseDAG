//! Test-only comparison using the dormant GHOSTDAG scoring code. Header replay
//! here grants no admission, storage, checkpoint or monetary authority.

use super::*;
use crate::{
    genesis_v3::dormant_native_genesis_envelope_v3_ns as genesis,
    header_v3::{canonical_block_header_bytes_v3, compute_block_hash_v3},
    pow::compare_pow_hash_to_target,
    pow_pulsehash_v1::{
        tests::{fork_study_chain, shake24_probe, study_config},
        PulseHashV1Chain,
    },
    pow_v3::v3_pow_preimage_bytes,
    retarget_v3::{
        expected_difficulty_for_pulsehash_d8_window_ns, expected_difficulty_for_v3_window_ns,
        V3RetargetSample, PRODUCTION_V3_RETARGET_WINDOW,
    },
};
use sha2::{Digest, Sha256};

mod mixed;

const START: u64 = 1_800_000_000_000_000_001;
const TICK: u64 = 500_000_000;
const K: usize = 3;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Probe {
    control: bool,
    red: bool,
    fraction_bits: u32,
    chain: String,
    genesis: String,
    tips: [String; 2],
    weights: [String; 2],
    selected: String,
    bits_nonce: [(u32, u64); 32],
    tip: String,
    total: String,
    transcript: String,
}

impl Probe {
    // Number of fast blocks, index of the merge header and its blue score.
    fn shape(&self) -> (usize, usize, u64) {
        match (self.red, self.fraction_bits) {
            (false, _) => (2, 4, 5),
            (true, 0) => (5, 13, 9),
            (true, 64) => (5, 13, 6),
            _ => panic!("unrecognized precision"),
        }
    }
}

fn probes() -> [Probe; 8] {
    serde_json::from_str(include_str!(
        "../../../../docs/fixtures/pulsehash_v1_1_forks.json"
    ))
    .unwrap()
}

// floor(2^320 / (T+1)). Starting at remainder 1, each step emits one
// quotient bit. T >= 1, so at most 320 bits are needed before accumulation.
fn scaled_work(bits: u32) -> Result<CandidateWork512, PulseError> {
    validate_v3_pow_target(bits)?;
    let mut divisor = CandidateWork512::default();
    for (i, chunk) in target_from_bits(bits).rchunks_exact(8).enumerate() {
        divisor.0[i] = u64::from_be_bytes(chunk.try_into().unwrap());
    }
    let one = CandidateWork512([1, 0, 0, 0, 0, 0, 0, 0]);
    divisor = divisor.checked_add(one)?;
    let mut remainder = one;
    let mut quotient = CandidateWork512::default();
    for _ in 0..320 {
        remainder.shift_left_one();
        quotient.shift_left_one();
        if remainder.compare(&divisor) != Ordering::Less {
            remainder = remainder.subtract(divisor);
            quotient.0[0] |= 1;
        }
    }
    Ok(quotient)
}

#[test]
fn precision_limits_and_carry_are_exact() {
    use crate::retarget::{CONSENSUS_MIN_TARGET_BITS, CONSENSUS_POW_LIMIT_BITS};

    let high = scaled_work(CONSENSUS_MIN_TARGET_BITS).unwrap();
    assert_eq!(high.0, [0, 0, 0, 0, 1_u64 << 63, 0, 0, 0]);
    let doubled = high.checked_add(high).unwrap();
    assert_eq!(doubled.0, [0, 0, 0, 0, 0, 1, 0, 0]);
    let easy = CONSENSUS_POW_LIMIT_BITS;
    let harder = easy - 1;
    let a = candidate_work(easy).unwrap();
    assert_eq!(a, candidate_work(harder).unwrap());
    let left = scaled_work(harder).unwrap();
    let right = scaled_work(easy).unwrap();
    assert_eq!(left.compare(&right), Ordering::Greater);
    for bits in [easy, harder, 0x1d00_ffff, 0x0101_0000, 0x1f7f_ffff] {
        let scaled = scaled_work(bits).unwrap();
        let plain = candidate_work(bits).unwrap();
        assert_eq!(scaled.0[1..], plain.0[..7]);
    }
    for bits in [0, 1, 0x2100_ffff, 0x2080_0000] {
        assert!(scaled_work(bits).is_err());
    }
}

// Four canonical target credits per sum. Python checks the strict order
// using exact fractions. This arithmetic example is not an admitted fork.
#[test]
fn scaled_aggregate_still_needs_a_tie_rule() {
    fn sum(a: u32, b: u32) -> CandidateWork512 {
        let mut total = scaled_work(a).unwrap();
        let other = scaled_work(b).unwrap();
        for _ in 0..3 {
            total = total.checked_add(other).unwrap();
        }
        total
    }

    let left = sum(0x207f_fff8, 0x207f_fff6);
    let right = sum(0x207f_fff5, 0x207f_fff7);
    assert_eq!(left, right);
    assert_eq!(left.decimal(), "147574119715634675930");
}

struct Study {
    chain: String,
    root: String,
    initial: BlockHeaderV3,
    matrix: Option<PulseHashV1Chain>,
}

impl Study {
    fn new(probe: &Probe) -> Self {
        let study = Self::with_config(probe.control, &study_config(3).unwrap());
        assert_eq!(study.chain, probe.chain);
        assert_eq!(study.root, probe.genesis);
        study
    }

    fn with_config(control: bool, config: &[u8]) -> Self {
        let label = "study-testnet";
        let initial = genesis(label, START).unwrap().header;
        let recipe = canonical_block_header_bytes_v3(&initial, label).unwrap();
        let chain = fork_study_chain(control, &recipe, config);
        let frozen = genesis(&chain, START).unwrap();
        assert_eq!(frozen.header, initial);
        let matrix = (!control).then(|| PulseHashV1Chain::new(&chain).unwrap());
        Self {
            chain,
            root: frozen.hash,
            initial,
            matrix,
        }
    }

    fn digest(&self, h: &BlockHeaderV3) -> Result<[u8; 32], &'static str> {
        let pre = v3_pow_preimage_bytes(h, &self.chain).map_err(|_| "header")?;
        Ok(match &self.matrix {
            Some(ctx) => ctx.template(&pre).hash_nonce(h.nonce),
            None => shake24_probe(&pre, h.nonce),
        })
    }

    // Only bits and nonces are imported. Independently reconstruct every
    // canonical header, block ID and digest transcript from the recipe.
    fn build(&self, probe: &Probe) -> Vec<BlockHeaderV3> {
        let mut ids = Vec::<String>::new();
        let mut transcript = Sha256::new();
        let mut headers = Vec::new();
        let (split, join, merge_score) = probe.shape();
        for (i, &(bits, nonce)) in probe.bits_nonce.iter().enumerate() {
            let mut h = self.initial.clone();
            h.parents = if i == 0 || i == split {
                vec![self.root.clone()]
            } else if i == join {
                vec![ids[split - 1].clone(), ids[join - 1].clone()]
            } else {
                vec![ids[i - 1].clone()]
            };
            h.parents.sort();
            h.height = (if i < split { i } else { i - split }) as u64 + 1;
            h.blue_score = if i < join {
                h.height
            } else {
                merge_score + (i - join) as u64
            };
            let spacing = if i < split { TICK / 2 } else { TICK };
            h.timestamp_ns = START + h.height * spacing;
            h.difficulty = bits;
            h.nonce = nonce;
            let id = compute_block_hash_v3(&h, &self.chain).unwrap();
            transcript.update(hex::decode(&id).unwrap());
            transcript.update(self.digest(&h).unwrap());
            ids.push(id);
            headers.push(h);
        }
        assert_eq!(ids[split - 1], probe.tips[0]);
        assert_eq!(ids[join - 1], probe.tips[1]);
        assert_eq!(ids[31], probe.tip);
        assert_eq!(hex::encode(transcript.finalize()), probe.transcript);
        headers
    }

    fn replay(
        &self,
        input: &[BlockHeaderV3],
        precision: u32,
    ) -> Result<CandidateGhostdagEvaluation, &'static str> {
        self.replay_with_divisor(input, precision, 2)
    }

    fn replay_with_divisor(
        &self,
        input: &[BlockHeaderV3],
        precision: u32,
        divisor: i64,
    ) -> Result<CandidateGhostdagEvaluation, &'static str> {
        if input.is_empty() || input.len() > 32 {
            return Err("budget");
        }
        let mut headers = BTreeMap::from([(self.root.clone(), self.initial.clone())]);
        let mut keys = vec![(0, self.root.clone())];
        for h in input {
            let digest = self.digest(h)?;
            if !compare_pow_hash_to_target(&digest, &target_from_bits(h.difficulty)) {
                return Err("proof");
            }
            let id = compute_block_hash_v3(h, &self.chain).map_err(|_| "hash")?;
            if headers.insert(id.clone(), h.clone()).is_some() {
                return Err("duplicate");
            }
            keys.push((h.height, id));
        }
        for h in input {
            let mut height = 0;
            if h.parents.is_empty() {
                return Err("untrusted root");
            }
            for hash in &h.parents {
                let parent = headers.get(hash).ok_or("missing parent")?;
                if parent.timestamp_ns >= h.timestamp_ns {
                    return Err("time");
                }
                height = height.max(parent.height);
            }
            if height.checked_add(1) != Some(h.height) {
                return Err("height");
            }
        }
        keys.sort_unstable();
        let ordered = keys.into_iter().map(|(_, id)| id).collect();
        let credit = match precision {
            0 => candidate_work,
            64 => scaled_work,
            _ => return Err("precision"),
        };
        // Provisional metadata only. Check every selected history, including
        // both sides of the fork, before returning any result to the test.
        let scores = score_ordered(&self.root, &headers, ordered, K, credit);
        let trial = scores.map_err(|_| "score")?;
        for (id, meta) in &trial.blocks {
            if id == &self.root {
                continue;
            }
            let mut samples = Vec::new();
            let mut current = meta.selected_parent.as_ref();
            while let Some(parent) = current {
                let h = &headers[parent];
                samples.push(V3RetargetSample {
                    timestamp_ns: h.timestamp_ns,
                    bits: h.difficulty,
                });
                if samples.len() == PRODUCTION_V3_RETARGET_WINDOW {
                    break;
                }
                current = trial.blocks[parent].selected_parent.as_ref();
            }
            let decision = match divisor {
                2 => expected_difficulty_for_v3_window_ns(&samples),
                8 => expected_difficulty_for_pulsehash_d8_window_ns(&samples),
                _ => return Err("unsupported work divisor"),
            }
            .map_err(|_| "window")?;
            if decision.expected_bits != headers[id].difficulty {
                return Err("unexpected bits");
            }
        }
        Ok(trial)
    }
}

#[test]
fn mixed_target_forks_and_header_replay() {
    for probe in probes() {
        let study = Study::new(&probe);
        let rows = study.build(&probe);
        let p = probe.fraction_bits;
        assert!(matches!(p, 0 | 64));
        let trial = study.replay(&rows, p).unwrap();
        for (id, weight) in probe.tips.iter().zip(&probe.weights) {
            assert_eq!(&trial.blocks[id].blue_work.decimal(), weight);
        }
        let (split, join, score) = probe.shape();
        let merge = compute_block_hash_v3(&rows[join], &study.chain).unwrap();
        let meta = &trial.blocks[&merge];
        assert_eq!(meta.selected_parent.as_ref(), Some(&probe.selected));
        let fast = probe.selected == probe.tips[0];
        assert_eq!(fast, p == 64);
        let (side_start, side_end) = if fast { (split, join) } else { (0, split) };
        let side = if probe.red {
            assert!(meta.merge_blues.is_empty());
            &meta.merge_reds
        } else {
            assert!(meta.merge_reds.is_empty());
            &meta.merge_blues
        };
        assert_eq!(side.len(), side_end - side_start);
        for (i, id) in side.iter().enumerate() {
            let block = &rows[side_start + i];
            assert_eq!(id, &compute_block_hash_v3(block, &study.chain).unwrap());
        }
        assert_eq!(meta.blue_score, score);
        let end = &trial.blocks[&probe.tip];
        assert_eq!(end.blue_score, 32 - meta.merge_reds.len() as u64);
        assert_eq!(end.blue_work.decimal(), probe.total);
        assert_eq!(trial.blocks.len(), 33);

        // Recompute metadata from a serialized prefix, retaining no trusted
        // scores. Replay all headers after a reversed-order delivery.
        let bytes = serde_json::to_vec(&rows[..16]).unwrap();
        let mut restored: Vec<BlockHeaderV3> = serde_json::from_slice(&bytes).unwrap();
        let prefix = study.replay(&restored, p).unwrap();
        for (id, entry) in prefix.blocks {
            assert_eq!(trial.blocks[&id], entry);
        }
        restored.extend_from_slice(&rows[16..]);
        restored.reverse();
        assert_eq!(study.replay(&restored, p).unwrap(), trial);

        // Every proof still meets its own target. Switching weights changes
        // the selected history. With reds, the committed score already fails
        // before the expected-bits check because the paths differ in length.
        let switched = study.replay(&rows, 64 - p);
        if probe.red {
            assert_eq!(switched, Err("score"));
        } else {
            assert_eq!(switched, Err("unexpected bits"));
        }
        let mut missing = rows.clone();
        missing.remove(side_start);
        assert_eq!(study.replay(&missing, p), Err("missing parent"));
        let mut duplicate = rows.clone();
        duplicate[0] = rows[1].clone();
        assert_eq!(study.replay(&duplicate, p), Err("duplicate"));
        let mut bad = rows.clone();
        let h = &mut bad[side_start + 1];
        let target = target_from_bits(h.difficulty);
        h.nonce = (0..1024)
            .find(|&n| {
                let mut changed = h.clone();
                changed.nonce = n;
                !compare_pow_hash_to_target(&study.digest(&changed).unwrap(), &target)
            })
            .unwrap();
        assert_eq!(study.replay(&bad, p), Err("proof"));

        // Supplying these study headers cannot change the legacy trial entry point.
        let mut map = BTreeMap::from([(study.root.clone(), study.initial.clone())]);
        for h in &rows {
            map.insert(compute_block_hash_v3(h, &study.chain).unwrap(), h.clone());
        }
        let tips = std::slice::from_ref(&probe.tip);
        let run = derive_dormant_native_v3_ghostdag_trial;
        let legacy = run(&study.chain, START, &study.root, tips, &map, K);
        assert!(legacy.is_err());

        let other = probes().into_iter().find(|r| r.control != probe.control);
        let foreign = Study::new(&other.unwrap());
        assert_ne!(study.root, foreign.root);
        assert!(foreign.replay(&rows, p).is_err());
    }
}

#[test]
fn capacity_changes_match_rolling_retarget_vectors() {
    let traces: Vec<Vec<(u64, u32)>> = serde_json::from_str(include_str!(
        "../../../../docs/fixtures/pulsehash_v1_1_capacity.json"
    ))
    .unwrap();
    assert_eq!(traces.len(), 5);
    assert_eq!(PRODUCTION_V3_RETARGET_WINDOW, 20);
    for trace in traces {
        assert_eq!(trace.len(), 76);
        let mut bits = 0x1d00ffff;
        let mut time = START;
        let mut history: Vec<_> = (0..20)
            .map(|i| V3RetargetSample {
                timestamp_ns: START - i * TICK,
                bits,
            })
            .collect();
        for (interval, expected) in trace {
            time += interval;
            history.rotate_right(1);
            history[0] = V3RetargetSample {
                timestamp_ns: time,
                bits,
            };
            let decision = expected_difficulty_for_v3_window_ns(&history).unwrap();
            assert_eq!(decision.expected_bits, expected);
            bits = decision.expected_bits;
        }
    }
}

// Abstract event IDs preserve the Python tie order. No PoW admission here.
#[test]
fn arrival_views_match_q64_scoring_and_selected_retarget() {
    type Row = (u64, i32, Vec<usize>, usize, u32, u64, String);
    let traces: Vec<Vec<Row>> = serde_json::from_str(include_str!(
        "../../../../docs/fixtures/pulsehash_v1_1_arrivals.json"
    ))
    .unwrap();
    assert_eq!(traces.len(), 6);
    let id = |i: usize| format!("{i:064x}");
    let jitter: Vec<(i64, Vec<Row>)> = serde_json::from_str(include_str!(
        "../../../../docs/fixtures/pulsehash_v1_1_jitter.json"
    ))
    .unwrap();
    assert_eq!(jitter.len(), 6);
    assert!(jitter.iter().all(|(_, rows)| rows.len() == 115));
    assert!(traces.iter().all(|rows| rows.len() == 77));
    let fixed = traces.into_iter().map(|rows| (2, rows));
    let peers: Vec<(i64, Vec<Row>)> = serde_json::from_str(include_str!(
        "../../../../docs/fixtures/pulsehash_v1_1_peer_views.json"
    ))
    .unwrap();
    assert_eq!(peers.len(), 6);
    for (divisor, trace) in fixed.chain(jitter).chain(peers) {
        let mut initial = genesis("study-testnet", START).unwrap().header;
        initial.difficulty = 0x1d00ffff;
        let mut headers = BTreeMap::from([(id(0), initial.clone())]);
        let mut order = vec![id(0)];
        for (time, _, tips, _, bits, score, _) in &trace {
            let mut h = initial.clone();
            h.parents = tips.iter().copied().map(id).collect();
            let tallest = h.parents.iter().map(|p| headers[p].height).max().unwrap();
            h.height = tallest + 1;
            h.timestamp_ns = START + *time;
            h.blue_score = *score;
            h.difficulty = *bits;
            let name = id(order.len());
            headers.insert(name.clone(), h);
            order.push(name);
        }
        let trial = score_ordered(&id(0), &headers, order, K, scaled_work).unwrap();
        for (index, (_, _, _, selected, bits, _, work)) in trace.iter().enumerate() {
            let meta = &trial.blocks[&id(index + 1)];
            assert_eq!(meta.selected_parent.as_ref(), Some(&id(*selected)));
            assert_eq!(meta.blue_work.decimal(), *work);
            let mut samples = Vec::new();
            let mut current = meta.selected_parent.as_ref();
            while let Some(parent) = current {
                let h = &headers[parent];
                samples.push(V3RetargetSample {
                    timestamp_ns: h.timestamp_ns,
                    bits: h.difficulty,
                });
                if samples.len() == 20 {
                    break;
                }
                current = trial.blocks[parent].selected_parent.as_ref();
            }
            let mut time = START;
            while samples.len() < 20 {
                time -= TICK;
                samples.push(V3RetargetSample {
                    timestamp_ns: time,
                    bits: initial.difficulty,
                });
            }
            let decision = expected_difficulty_for_v3_window_ns(&samples).unwrap();
            let expected = study_adjustment(samples[0].bits, decision.average_interval_ns, divisor);
            if divisor == 2 {
                assert_eq!(expected, decision.expected_bits);
            }
            if divisor == 8 {
                let d8 = expected_difficulty_for_pulsehash_d8_window_ns(&samples).unwrap();
                assert_eq!(expected, d8.expected_bits);
            }
            assert_eq!(expected, *bits);
        }
    }
}

// Test-only sensitivity rule. The dormant retarget implementation stays fixed.
fn study_adjustment(bits: u32, mean: u64, divisor: i64) -> u32 {
    use crate::pow::bits_from_target;
    use crate::retarget::{
        consensus_min_target, consensus_pow_limit_target,
        consensus_target_multiplier_bps_from_work_multiplier, scale_target_ratio,
    };

    assert!(matches!(divisor, 2 | 4 | 8));
    let delta = (TICK * 10_000 / mean.max(1)) as i64 - 10_000;
    let change = i64::from(delta.abs() > 800) * (delta / divisor);
    let multiplier = (10_000 + change).clamp(8000, 12500) as u64;
    let ratio = consensus_target_multiplier_bps_from_work_multiplier(multiplier);
    let current = target_from_bits(bits);
    let (mut scaled, overflow) = scale_target_ratio(&current, ratio, 10_000);
    assert!(!overflow);
    if ratio > 10_000 {
        let mut residue = 0u64;
        for byte in current {
            residue = (residue * 256 + u64::from(byte)) % 10_000;
        }
        if !(residue * ratio).is_multiple_of(10_000) {
            for byte in scaled.iter_mut().rev() {
                let (next, carry) = byte.overflowing_add(1);
                *byte = next;
                if !carry {
                    break;
                }
            }
        }
    }
    let bounded = scaled.clamp(consensus_min_target(), consensus_pow_limit_target());
    bits_from_target(&bounded)
}

//! How fast blocks appear when they need time to reach the other miners.
//!
//! Every block is found by another miner. A miner sees a block `delay` after it was
//! found, builds on the parents that the index proposes and mines on them until it sees
//! something new. Finding a block is a Poisson process whose rate follows from the real
//! difficulty of that template. No proof is computed and no time is waited for.

use super::{
    tests::{chain, genesis, header, Rng},
    *,
};
use crate::{
    pow::{target_from_bits, PowTarget},
    retarget_v3::expected_difficulty_for_pulsehash_d8_window_ns,
};

/// Another rule than the one in use.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Trial {
    /// The mean between selected blocks, as before 31 December 2026.
    Selected,
    /// The rule in use, over another number of selected blocks.
    Window(usize),
}

impl GhostdagIndexV3 {
    pub(super) fn trial_bits(&self, selected: Index, trial: Trial) -> u32 {
        let window = match trial {
            Trial::Selected => PRODUCTION_V3_RETARGET_WINDOW,
            Trial::Window(window) => window,
        };
        let mut samples: Vec<_> = self
            .selected_chain(selected)
            .take(window)
            .map(|index| V3BlueRetargetSample::from(&self.nodes[index].header))
            .collect();
        let decision = if trial == Trial::Selected {
            let samples: Vec<_> = samples.iter().map(|blue| blue.sample).collect();
            expected_difficulty_for_pulsehash_d8_window_ns(&samples)
        } else {
            // The two ends have the same mean as the whole window.
            samples = vec![samples[0], samples[samples.len() - 1]];
            samples.dedup();
            expected_difficulty_for_pulsehash_d8_blue_window_ns(&samples)
        };
        decision.unwrap().expected_bits
    }
}

#[derive(Debug)]
struct Speed {
    blocks: f64,
    selected: f64,
    /// Economic positions, which release the subsidy.
    blue: f64,
    red_percent: f64,
}

pub(super) fn fraction(target: &PowTarget) -> f64 {
    target
        .iter()
        .rev()
        .fold(0.0, |sum, byte| (sum + f64::from(*byte)) / 256.0)
}

/// Rates per second in the second half of `seconds`. With the easiest difficulty the
/// miners together find `limit` blocks per second.
fn run(count_blues: bool, delay: f64, limit: f64, seconds: f64, seed: u64) -> Speed {
    let first = genesis();
    let start = first.timestamp_ns;
    let hashes = limit / fraction(&target_from_bits(first.difficulty));
    let mut index = GhostdagIndexV3::new(&chain(), &first, GHOSTDAG_K_V3).unwrap();
    index.trial = (!count_blues).then_some(Trial::Selected);
    let mut rng = Rng(seed);
    let mut on_the_way: std::collections::VecDeque<(f64, BlockHeaderV3)> = Default::default();
    let (mut now, mut found, mut half) = (0.001, 0_u64, None);
    while now < seconds {
        let at = start + (now * 1e9) as u64;
        let parents = index.mining_parents(at).unwrap().parents;
        let mut block = header(&index, parents, at);
        let rate = hashes * fraction(&target_from_bits(block.difficulty));
        let chance = (rng.below(1 << 52) + 1) as f64 / (1_u64 << 52) as f64;
        let next = now - chance.ln() / rate;
        // Memoryless: after a change of work the search starts again.
        if let Some((arrival, seen)) = on_the_way.front().filter(|(arrival, _)| *arrival <= next) {
            now = *arrival;
            index.insert_unsolved(seen).unwrap();
            on_the_way.pop_front();
        } else {
            now = next;
            found += 1;
            block.timestamp_ns = (start + (now * 1e9) as u64).max(at + 1);
            block.nonce = found;
            on_the_way.push_back((now + delay, block));
        }
        if half.is_none() && now >= seconds / 2.0 {
            half = Some((now, index.nodes.len(), index.best));
        }
    }
    let (since, blocks, best) = half.unwrap();
    let time = now - since;
    let (mut selected, mut at) = (0, index.best);
    while at > best {
        selected += 1;
        at = index.nodes[at].selected.unwrap();
    }
    let blue = index.nodes[index.best].blue_score - index.nodes[best].blue_score;
    let blocks = (index.nodes.len() - blocks) as f64;
    Speed {
        blocks: blocks / time,
        selected: f64::from(selected) / time,
        blue: blue as f64 / time,
        red_percent: 100.0 * (blocks - blue as f64).max(0.0) / blocks,
    }
}

/// The tables of `docs/GD08_BLOCK_RATE.md`, in their order.
#[test]
#[ignore = "table"]
fn cadence_table() {
    println!("former rule, 3,000 seconds, mean of two seeds");
    for delay in [0.001, 0.05, 0.1, 0.2, 0.3, 0.4] {
        let [a, b] = std::thread::scope(|threads| {
            [7, 1_234_567]
                .map(|seed| threads.spawn(move || run(false, delay, 100.0, 3_000.0, seed)))
                .map(|thread| thread.join().unwrap())
        });
        println!(
            "delay {delay}: blocks {:.2} selected {:.2} issuance {:.2}",
            (a.blocks + b.blocks) / 2.0,
            (a.selected + b.selected) / 2.0,
            (a.blue + b.blue) / 4.0,
        );
    }
    println!("former rule without equilibrium, 2,000 seconds, one seed");
    // It reaches whatever the miners can do.
    for (delay, limit) in [(0.5, 20.0), (0.5, 40.0), (1.0, 20.0)] {
        let speed = run(false, delay, limit, 2_000.0, 7);
        println!(
            "delay {delay} limit {limit}: blocks {:.1} blue {:.1} red {:.0}%",
            speed.blocks, speed.blue, speed.red_percent
        );
    }
    println!("counting blue blocks, 2,000 seconds, one seed");
    for delay in [0.001, 0.1, 0.2, 0.4, 0.5, 1.0, 2.0] {
        let speed = run(true, delay, 100.0, 2_000.0, 7);
        println!(
            "delay {delay}: blocks {:.2} selected {:.2} red {:.0}%",
            speed.blocks, speed.selected, speed.red_percent
        );
    }
}

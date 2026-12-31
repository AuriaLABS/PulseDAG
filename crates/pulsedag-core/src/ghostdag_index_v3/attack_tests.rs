//! What a miner can gain from its own timestamps and from holding blocks back.
//!
//! As in `cadence_tests`, block discovery is a random process whose rate follows from the
//! real difficulty of each template. Here one miner has a share of the hash rate and does
//! not follow the usual behavior.

use std::collections::{BTreeSet, VecDeque};

use super::{
    cadence_tests::fraction,
    tests::{chain, genesis, header, Rng},
    *,
};
use crate::pow::target_from_bits;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Plan {
    /// Usual blocks, dated as late as nodes accept.
    Late,
    /// Usual blocks, dated as early as the parents allow.
    Early,
    /// A branch of its own, dated late and shown after this many seconds.
    Branch(f64),
}

/// A node accepts blocks up to this far ahead of its clock.
const AHEAD: f64 = 2.0;

#[derive(Debug, Clone, Copy)]
pub(super) struct Case {
    /// The proposed rule over so many selected blocks, or the rule in use.
    pub blue_window: Option<usize>,
    pub delay: f64,
    pub share: f64,
    pub plan: Plan,
}

/// Blue blocks per second, and the share of them that belongs to the attacker.
pub(super) fn run(case: Case, seconds: f64, seed: u64) -> (f64, f64, f64) {
    let first = genesis();
    let start = first.timestamp_ns;
    let clock = |now: f64| start + (now * 1e9) as u64;
    let hashes = 64.0 / fraction(&target_from_bits(first.difficulty));
    let mut index = GhostdagIndexV3::new(&chain(), &first, GHOSTDAG_K_V3).unwrap();
    index.blue_window = case.blue_window;
    let mut own = index.clone();
    let mut rng = Rng(seed);
    let mut on_the_way: VecDeque<(f64, BlockHeaderV3)> = VecDeque::new();
    let mut hidden: Vec<BlockHeaderV3> = Vec::new();
    let mut branch: Option<(f64, BlockId)> = None;
    let mut attacker: BTreeSet<BlockId> = BTreeSet::new();
    let (mut now, mut found, mut half) = (0.001, 0_u64, None);
    // The attacker starts once the difficulty has settled.
    let begin = seconds / 4.0;
    while now < seconds {
        let parents = index.mining_parents(clock(now)).unwrap();
        let usual = header(&index, parents.parents.clone(), parents.timestamp_ns);
        let attack = now >= begin && case.share > 0.0;
        // `own` knows every block at once, also those still on the way to the others.
        let special = attack.then(|| match (case.plan, &branch) {
            (Plan::Branch(_), Some((_, tip))) => {
                let newest = own.header(tip).unwrap().timestamp_ns;
                header(&own, vec![tip.clone()], clock(now + AHEAD).max(newest + 1))
            }
            (Plan::Branch(_), None) => {
                let tip = own.selected_tip().to_owned();
                let newest = own.header(&tip).unwrap().timestamp_ns;
                header(&own, vec![tip], clock(now + AHEAD).max(newest + 1))
            }
            (plan, _) => {
                let chosen = own.mining_parents(clock(now)).unwrap().parents;
                let newest = chosen.iter().map(|id| own.header(id).unwrap().timestamp_ns);
                let earliest = newest.max().unwrap() + 1;
                let time = match plan {
                    Plan::Late => clock(now + AHEAD).max(earliest),
                    _ => earliest,
                };
                header(&own, chosen, time)
            }
        });
        let mut wait = |block: &BlockHeaderV3, share: f64| {
            let rate = share * hashes * fraction(&target_from_bits(block.difficulty));
            let chance = (rng.below(1 << 52) + 1) as f64 / (1_u64 << 52) as f64;
            now - chance.ln() / rate
        };
        let theirs = wait(&usual, if attack { 1.0 - case.share } else { 1.0 });
        let ours = special
            .as_ref()
            .map_or(f64::INFINITY, |block| wait(block, case.share));
        let arrival = on_the_way.front().map_or(f64::INFINITY, |(at, _)| *at);
        let show = match (case.plan, &branch) {
            (Plan::Branch(after), Some((since, _))) => since + after,
            _ => f64::INFINITY,
        };
        now = theirs.min(ours).min(arrival).min(show);
        if now == show {
            on_the_way.extend(hidden.drain(..).map(|block| (now + case.delay, block)));
            on_the_way
                .make_contiguous()
                .sort_by(|a, b| a.0.total_cmp(&b.0));
            branch = None;
        } else if now == arrival {
            let (_, block) = on_the_way.pop_front().unwrap();
            index.insert_unsolved(&block).unwrap();
        } else {
            found += 1;
            let mut block = if now == ours { special.unwrap() } else { usual };
            block.nonce = found;
            // A miner refreshes the time of its work. This cannot change the bits.
            if now != ours {
                block.timestamp_ns = block.timestamp_ns.max(clock(now));
            }
            let id = own.insert_unsolved(&block).unwrap();
            if now == ours {
                attacker.insert(id.clone());
            }
            if now == ours && matches!(case.plan, Plan::Branch(_)) {
                let since = branch.as_ref().map_or(now, |(since, _)| *since);
                branch = Some((since, id));
                hidden.push(block);
            } else {
                on_the_way.push_back((now + case.delay, block));
            }
        }
        if half.is_none() && now >= seconds / 2.0 {
            half = Some((now, index.best));
        }
    }
    let (since, best) = half.unwrap();
    let (mut blue, mut theirs, mut red, mut at) = (0_u64, 0_u64, 0_u64, index.best);
    while at > best {
        let id = index.nodes[at].id.clone();
        for (id, role) in index.order_tail(&id).unwrap() {
            let ours = u64::from(attacker.contains(id));
            if role == DormantGd08Role::MergeRed {
                red += ours;
            } else {
                blue += 1;
                theirs += ours;
            }
        }
        at = index.nodes[at].selected.unwrap();
    }
    (
        blue as f64 / (now - since),
        theirs as f64 / blue as f64,
        red as f64 / (red + theirs).max(1) as f64,
    )
}

/// The gain is the attacker's share of the paid blocks against its share of the hash rate.
#[test]
#[ignore = "table"]
fn attack_table() {
    let plans = [
        Plan::Late,
        Plan::Early,
        Plan::Branch(1.0),
        Plan::Branch(3.0),
        Plan::Branch(8.0),
        Plan::Branch(15.0),
    ];
    for blue_window in [None, Some(20), Some(120), Some(600)] {
        for (share, delay) in [(0.1, 0.2), (0.33, 0.2), (0.33, 1.0), (0.45, 0.2)] {
            // The rule in use has no equilibrium there.
            if blue_window.is_none() && delay > 0.4 {
                continue;
            }
            for plan in plans {
                let case = Case {
                    blue_window,
                    delay,
                    share,
                    plan,
                };
                let runs: Vec<_> = [7, 1234567, 99]
                    .map(|seed| run(case, 3_000.0, seed))
                    .to_vec();
                let mean = |of: fn(&(f64, f64, f64)) -> f64| {
                    runs.iter().map(of).sum::<f64>() / runs.len() as f64
                };
                println!(
                    "{blue_window:?} share {share} delay {delay} {plan:?}: {:.2}/s, gain {:.2}, red {:.0}%",
                    mean(|r| r.0),
                    mean(|r| r.1) / share,
                    100.0 * mean(|r| r.2)
                );
            }
        }
    }
}

/// The proposed rule without an attacker is the one of `cadence_tests`.
#[test]
fn counting_blue_blocks_keeps_the_rate_under_delay_and_attack() {
    for (share, delay, plan) in [
        (0.0, 0.0, Plan::Late),
        (0.0, 0.5, Plan::Late),
        (0.33, 0.3, Plan::Late),
        (0.33, 0.3, Plan::Branch(3.0)),
    ] {
        let case = Case {
            blue_window: Some(PRODUCTION_V3_RETARGET_WINDOW),
            delay,
            share,
            plan,
        };
        let (rate, theirs, _) = run(case, 600.0, 7);
        assert!((1.6..=2.3).contains(&rate), "{case:?} {rate}");
        assert!(theirs <= share * 1.2, "{case:?} {theirs}");
    }
}

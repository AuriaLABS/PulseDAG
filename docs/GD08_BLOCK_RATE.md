# Block rate and issuance of GD-08 under network delay

Status: on 31 December 2026 the owner adopted the rule below for the testnet. The GD-08 index
and the K=32 settlement identity use it. Nothing is activated: monetary mining stays off.

## Problem

Difficulty aimed at 500 ms between blocks of the *selected chain*. The monetary schedule
gives each *blue* block 500 ms of economic time, also the merged ones. Both agree only if
no blocks are found in parallel.

If a block needs time to reach the other miners, some work of the network goes into parallel
blocks. The selected chain slows down, so difficulty falls until that chain alone makes two
blocks per second again. All other blue blocks come on top, and each one releases subsidy.

With a delay of `d` seconds the selected chain grows by about `r / (1 + r d)` for `r` blocks
per second. Holding that at 2 needs `r = 2 / (1 - 2 d)`. From half a second on no rate is
enough and difficulty falls to its minimum.

## Measured with the former rule

The real index with K=32, its parent choice and its difficulty; block discovery is a random
process and the delay is the same between all miners. 3,000 simulated seconds, second half,
mean of two seeds:

| Delay | Blocks per second | Selected chain | Issuance against the schedule |
| ---: | ---: | ---: | ---: |
| 1 ms | 1.83 | 1.82 | 0.91 |
| 50 ms | 2.07 | 1.86 | 1.03 |
| 100 ms | 2.37 | 1.89 | 1.19 |
| 200 ms | 3.29 | 1.95 | 1.65 |
| 300 ms | 4.97 | 1.98 | 2.5 |
| 400 ms | 10.0 | 2.00 | 5.0 |

From 500 ms on it only stops at the lowest difficulty. With miners that could then find 20
or 40 blocks per second (2,000 seconds, one seed):

| Delay | Limit | Blocks per second | Blue | Red |
| ---: | ---: | ---: | ---: | ---: |
| 500 ms | 20 | 19.9 | 17.9 | 10% |
| 500 ms | 40 | 40.1 | 18.7 | 53% |
| 1,000 ms | 20 | 19.9 | 9.4 | 53% |

The cap on supply holds in every case. What breaks is its calendar, and the statement of
`MONETARY_POLICY_V3_0_0.md` that DAG width never determines gross issuance. The cadence
trials behind 500 ms ran on one machine, where the delay is nearly zero.

## The rule

The window of 20 selected ancestors and everything else stay as they were, but its time is
divided by the **blue score gained in it** instead of the number of its intervals. Blue score is already in
each header and already checked. The same trial, 2,000 seconds, one seed:

| Delay | Blocks per second | Selected chain | Red |
| ---: | ---: | ---: | ---: |
| 1 ms | 1.86 | 1.85 | 0% |
| 100 ms | 1.90 | 1.58 | 0% |
| 200 ms | 1.92 | 1.37 | 0% |
| 400 ms | 1.94 | 1.08 | 0% |
| 500 ms | 1.97 | 0.98 | 0% |
| 1,000 ms | 1.99 | 0.67 | 0% |
| 2,000 ms | 1.98 | 0.40 | 0% |

The rate then stays between 7% and 0% below two per second. The dead band of the retarget
rule (no correction within 8%) is the likely cause of the rest.

## Attacks

One miner with a share of the hash rate that dates its blocks as late as nodes accept (two
seconds ahead), as early as its parents allow, or mines a late-dated branch of its own and
shows it after some seconds. *Gain* is its share of the paid blocks against its share of the
hash rate. 3,000 simulated seconds, second half, mean of three seeds, delay 0.2 s:

| Behavior | Share | Former rule: blocks/s, gain | This rule: blocks/s, gain |
| --- | ---: | ---: | ---: |
| Late dates | 33% | 2.5, 1.02 | 1.84, 0.99 |
| Early dates | 33% | 2.5, 1.02 | 1.85, 1.00 |
| Branch shown after 3 s | 33% | 4.6, 0.96 | 1.89, 1.01 |
| Branch shown after 8 s | 33% | 3.9, 0.48 | 1.88, 1.00 |
| Branch shown after 15 s | 33% | 3.3, 0.01 | 1.90, 0.67 |
| Late dates | 45% | 2.3, 1.02 | 1.83, 1.01 |
| Branch shown after 3 s | 45% | 4.5, 0.91 | 1.89, 1.03 |

With the former rule a held-back branch more than doubles the block rate. With this one no
plan gained more than 3%, which is the noise between seeds, and none moved the rate.
With a delay of 1 s and a share of 33% it is the same: 1.92 to 1.99 blocks per second, gain
0.63 to 1.01.

**A longer window makes it worse.** Over 120 or 600 selected blocks the same rule swings:
the rate falls to between 0.6 and 1.3 blocks per second over 120, because each block corrects
again an error that the window still remembers. Keep 20, or change the correction as well.

## Where it applies

- `docs/fixtures/pulsehash_v1_1_work_profile_d8_blue.txt`: complete text of the rules, SHA-256
  `bae71ee5ef63b7321725a516a1fbe81dc095787b2676572e2995d34fe9dae37c`.
- `scripts/pulsehash_d8_blue.py` writes 52 windows from that text;
  `expected_difficulty_for_pulsehash_d8_blue_window_ns` gives the same in Rust.
- The GD-08 index always uses it, and a GD-08 journal opens only under a signed pin with this
  digest. The settlement chain cannot be pinned to the former rule.
- The K=32 settlement identity changed with it, to chain `cf99e35e…` and genesis
  `2f37698e…`. **Histories, keystores and pins of the study made before cannot be used.**
- The older bounded studies (K=3 and the K=32 header boundary) keep the former rule, to which
  their identities commit. Without merges both rules agree.
- The fifth offline identity vector of #1049, `offline_genesis_1049_blue.json`, commits to the
  new digest. The four before it keep the former one.

Not covered: sudden changes of hash rate, delays that differ between miners, several
attackers, attacks on the network itself, and work spent on red blocks, which neither rule
counts.

## Effect on the depth limits

`GD08_DEPTH_LIMITS.md` gives times at eight blocks per second. That is wrong as a target:
the approved cadence is two. At two blue blocks per second:

| Limit | Value | As written there | At the approved cadence |
| --- | ---: | ---: | ---: |
| Merge depth | 4,800 | 10 minutes | 40 minutes |
| Finality depth | 28,800 | 1 hour | 4 hours |

The measured costs of that document belong to the number of blocks and stay valid. The
values are usable: a partition of up to about four hours still heals.

## Reproduce

`cargo test --release -p pulsedag-core --lib --features pulsehash-study cadence_table -- --ignored --nocapture`

It prints the first three tables in the order of this document and takes about 10 minutes on
two cores. `attack_table` prints the attacks.

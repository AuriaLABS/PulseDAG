# Block rate and issuance of GD-08 under network delay

Status: finding and proposal of 31 December 2026. Nothing is approved and no rule in use
changes. It affects the D=8 work rules, whose digest is pinned, and therefore every identity.

## Problem

Difficulty aims at 500 ms between blocks of the *selected chain*. The monetary schedule
gives each *blue* block 500 ms of economic time, also the merged ones. Both agree only if
no blocks are found in parallel.

If a block needs time to reach the other miners, some work of the network goes into parallel
blocks. The selected chain slows down, so difficulty falls until that chain alone makes two
blocks per second again. All other blue blocks come on top, and each one releases subsidy.

With a delay of `d` seconds the selected chain grows by about `r / (1 + r d)` for `r` blocks
per second. Holding that at 2 needs `r = 2 / (1 - 2 d)`. From half a second on no rate is
enough and difficulty falls to its minimum.

## Measured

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

## Proposal

Keep the window of 20 selected ancestors and everything else, but divide its time by the
**blue score gained in it** instead of the number of its intervals. Blue score is already in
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

Not covered: miners who choose their timestamps or hold blocks back, delays that differ
between miners, changes of hash rate, and work spent on red blocks, which this rule does not
count. These need a trial before the rule is frozen.

It needs a new text and digest of the work rules, new vectors in Rust and Python, and new
study identities, because every header after the first merge would have other bits.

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

It prints the three tables in the order of this document and takes about 10 minutes on two cores.

# PulseHash search economics and work accounting

13 December 2026 · Research for #1628 and #1601/PQ-13 · Inactive

**Decision for this review.** Keep selection open. Use the matrix-free full-round control
as the conservative comparison for the next measurement. A smaller CPU time alone cannot
justify either the quantized matrix or the reduced-round margin. There is no evidence here
of quantum resistance, energy savings, a full PoW collision or an active consensus change.

## Scope and reproducibility

The code baseline is [#1707](https://github.com/AuriaLABS/PulseDAG/pull/1707)
at `d0ea7d42b5b9c082d9c1522e3eb4e339b172d81a`. Run from the repository root.

```sh
python3 scripts/pulsehash_pq13_study.py
python3 -O scripts/pulsehash_pq13_study.py
cargo test --locked -p pulsedag-core --lib pow_pulsehash_v1
```

[Python](../scripts/pulsehash_pq13_study.py) computes the search and economic scenarios,
replays the intermediate matrix pair and recomputes 13 fixed-spacing windows from integers.
[The fixture](fixtures/pulsehash_v1_1_retarget.json) pins compact bits, work multiplier
and exact work before and after each window. The Rust test exercises the actual dormant
retarget and GHOSTDAG work functions. No floating-point number influences consensus.
The search scenarios assume uniform independent outputs. They are sensitivity calculations,
not measured quantum performance or an estimate of network compromise.

## The relevant search space

For an inclusive target T, one ideal hash succeeds with p = (T+1)/2^256.
Classical mean attempts across fresh independent trials are 1/p. One fixed template has
N = 2^64 nonce choices. Its expected marked count is Np. Its chance of having any
solution is 1−(1−p)^N. A 256-bit output alone does not determine mining security.

| Compact bits | p per hash | Expected marked nonces | Chance of any hit | First peak j, density proxy |
| --- | ---: | ---: | ---: | ---: |
| 0x207fffff | 0.49999994 | 9.223e18 | ≈1 | Omitted, already easy |
| 0x1f7fffff | 0.001953125 | 3.603e16 | ≈1 | 17 |
| 0x1d00ffff | 2.32827e−10 | 4.295e9 | ≈1 | 51,472 |
| 0x1b00ffff | 3.55266e−15 | 65,535 | ≈1 | 13,176,895 |
| 0x19010000 | 5.42101e−20 | ≈1 | 0.632121 | Omitted, sparse |
| 0x01010000 | 2^−255 | 2^−191 | ≈3.186e−58 | Omitted, sparse |

With M marked nonces and j ideal Grover iterations, success is
`sin²((2j+1) asin(sqrt(M/N)))`. The table estimates the first peak by rounding
`π/(4 asin(sqrt(p))) − 1/2` for illustrative dense cases only. The actual M is unknown.
At M=0 every iteration fails. Substituting mean density in a sparse search can seriously
overstate success. At approximately one expected solution, about 36.8% of templates
have none. Extra valid templates may enlarge the space at a cost. Their construction,
validation and coherent access cannot be assumed free.

## Timing, cost and concentration

A 500 ms target cadence does not imply a 500 ms job lifetime. A new DAG parent may
reduce the value of an older job without invalidating it. Treat 5, 50 and 500 ms as
hypothetical usable windows after setup, communication and readout. For 0x1d00ffff,
reaching the first density peak would require respectively 10,294,400, 1,029,440
and 102,944 complete iterations/s. A complete iteration must reversibly evaluate the
nonce-dependent stages and comparator, uncompute workspace and perform diffusion.
The template prehash and fixed public matrix can be reused. No physical iteration
rate, error-correction overhead, qubit budget, energy or stale-work fraction is known.

At the same target, assume an illustrative 10,000 complete iterations/s, a single
measurement per worker and independent templates. Q4 is the chance of at least one
success for four workers, `1−(1−Q)^4`. C compares j independent classical hashes,
without equating one hash to one quantum iteration in time or cost.

| Window | j | Q | C | Q4 | Break-even iteration cost / hash cost |
| --- | ---: | ---: | ---: | ---: | ---: |
| 5 ms | 50 | 0.000002375 | 1.164e−8 | 0.000009500 | 204 |
| 50 ms | 500 | 0.0002333 | 1.164e−7 | 0.0009328 | 2,004 |
| 500 ms | 5,000 | 0.02311 | 1.164e−6 | 0.08927 | 19,849 |

The last column solves `j × cost_iteration / Q = cost_hash / p`, assuming identical
credit probability after success and zero fixed costs. Actual parity requires including
job preparation, cooling, capital, measurement, failed jobs, latency, reward eligibility
and blue/red classification. If a fraction f of comparable capacity gains an effective
credited-work factor a, its normalized share becomes `f a / (1−f+f a)`. For f=0.1
and a=4 it rises to 30.77%. These are example inputs. No share or takeover threshold
is inferred for PulseDAG. A global difficulty response cannot by itself equalize shares.
A quantum speed advantage can also vary with the target and job duration.

## Interrupted searches and template reuse · 14 December 2026

The earlier Q4 example gives each worker the full budget. Here one total
iteration budget is divided into r equal independent starts. Setup, readout
and verification are free in the model. A measured result only counts if
the job is still eligible. Discarding all but the last run models work
lost before measurement. These cases are hypothetical bounds on scheduling
assumptions for both candidates. They do not predict relative hardware speeds.

For a fixed template let q(M) be the single-start success probability above.
With M binomial(N,p), shared-template success averages 1−(1−q(M))^r over M.
Independent templates instead give 1−(1−E[q(M)])^r. Averaging before taking
the power overstates shared success when q varies and r exceeds one.
A template without a solution remains empty across all restarts.

| Starts | Sparse shared | Sparse independent | Dense all measured | Dense only last measured |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 49.5252% | 49.5252% | 2.31072% | 2.31072% |
| 2 | 53.2868% | 65.0784% | 1.15896% | 0.58117% |
| 4 | 37.7635% | 45.0818% | 0.58098% | 0.14556% |
| 8 | 23.5068% | 26.3902% | 0.29109% | 0.03643% |

Sparse uses 0x19010000 with 3,373,259,424 iterations, near the first peak
for exactly one marked nonce. The binomial recurrence includes M=0 through
24 and bounds omitted mass below 1e−23, excluding floating-point rounding.
The script also checks every marked subset of an eight-element domain for
four iteration counts. Dense uses 0x1d00ffff with 5,000 iterations and
the rounded mean marked count. Its two columns hold that count fixed.

Two independent starts can exceed the single-template availability ceiling
of 63.21% because each samples a new template. The same schedule reduces
success in the dense example. No universal restart rule follows. To compare
the actual designs, measure valid template diversity, preparation cost,
usable job durations, and credit after parent updates. Reversible circuit
costs and end-to-end energy remain open for both constructions.

## Retarget and GHOSTDAG boundary

The study uses 20 newest-first samples, 19 intervals, a 500 ms target, an inclusive
9,200–10,800 basis-point deadband, half damping and work multipliers clamped to
8,000–12,500. It rounds the reciprocal as in the repository and uses ceiling when
easing, then clamps and compact-encodes the target. For constant spacing starting
at 0x1d00ffff, the following are single decisions, not a dynamic convergence model.

| Interval | Next bits | Trial work floor(2^256/(T+1)) |
| --- | --- | ---: |
| 250 ms | 0x1d00cccc | 5,368,791,041 |
| 500 ms | 0x1d00ffff | 4,295,032,833 |
| 1,000 ms | 0x1d013ffe | 3,436,057,724 |

**Quantization finding.** At the easiest allowed target, 250 ms changes 0x207fffff to
0x20666665. Mean ideal trials rise from about 2.0 to 2.5. Both targets still receive
2 integer work units. This follows the trial floor rule. It establishes neither a fault
in the implementation nor exploitable fork choice. Exercise mixed-target sibling forks,
tie-breaking, changing hash share, timestamp skew and interrupted quantum jobs before
freezing work precision or bootstrap difficulty. Changing the weight formula would
require a separately reviewed consensus decision and new fixtures.

## Primitive and matrix review

[#1707 cross-check](https://github.com/AuriaLABS/PulseDAG/actions/runs/49118129376)
jobs 151093019412 (x86-64) and 151093019668 (ARM64) each passed 18 candidate tests.

| Same-run control | x86-64 | ARM64 |
| --- | ---: | ---: |
| Matrix / two stages without matrix, CPU cost per nonce | 1.459× | 1.694× |
| Matrix / two stages without matrix, CPU cost per header | 1.304× | 1.457× |
| Matched framing TurboSHAKE256 / SHAKE256, ns per nonce | 704.6 / 1212.8 | 686.8 / 1136.2 |
| Matched framing TurboSHAKE256 / SHAKE256, ns per header | 1223.8 / 2110.6 | 1173.6 / 1977.5 |

Compare within each row. Implementations and framing differ across benchmark families.
TurboSHAKE256 uses 12 rounds and SHAKE256 uses 24. More rounds increase the permutation
work but do not change the generic search exponent. Neither primitive's specification
certifies this PoW composition. The fixed public 4-bit matrix offers no demonstrated
barrier to parallel hardware. Its full rank before quantization says nothing about
injectivity after shifting and XOR. The script reproduces the [#1631 intermediate pair](https://github.com/AuriaLABS/PulseDAG/pull/1631#issuecomment-7457075526).
Those inputs are arbitrary S values. No two reachable header/nonce preimages are known
from that observation. No mining shortcut or independent human review is claimed.

## Open selection and release evidence

1. Compare reversible circuit depth, width and uncomputation for the exact framed
   alternatives. Retain the matrix only with a demonstrated benefit that justifies
   its extra review and verification cost. Measure CPU energy, end-to-end tails,
   GPU feasibility and rental concentration on identified hardware.
2. Run deterministic multi-parent replay with changing shares, propagation delay,
   repeated retargeting and validated non-genesis work. Track selected-chain rate,
   blue work, orphaned jobs and reward concentration separately.
3. Re-evaluate the approved algorithm, identity manifest and precise work rule on
   the final code. Joint technical review and explicit owner selection remain open.
   Full PQ-13 review is required before mainnet. No network activation follows.
   Transaction and checkpoint signature security is a separate assessment.

## References

- Boyer, Brassard, Høyer and Tapp, [Tight bounds on quantum searching](https://arxiv.org/abs/quant-ph/9605034), multiple solutions and unknown counts.
- Nerem and Gaur, [Conditions for advantageous quantum Bitcoin mining](https://doi.org/10.1016/j.bcra.2023.100141), cost and measurement timing. Its Bitcoin timing assumptions are not applied to the DAG.
- [RFC 9861](https://www.rfc-editor.org/rfc/rfc9861.html) and [FIPS 202](https://csrc.nist.gov/pubs/fips/202/final) for the primitive definitions.

## Reversible fixed-template comparison · 14 December 2026

Run `python3 scripts/pulsehash_reversible_study.py`. The table counts a
specific unoptimized logical schedule for evaluating and reversing the
nonce-dependent hash. The two rows for the matrix use different chain IDs
and hence different public coefficients. Precision itself costs nothing in
this hash circuit. The prehash and matrix are classical constants.

| Profile | Toffoli gates | Toffoli layers | Allocated logical wires |
| --- | ---: | ---: | ---: |
| Matrix v1.1 integer | 1,387,960 | 1,311,400 | 42,560 |
| Matrix v1.1 Q64 | 1,393,784 | 1,317,224 | 42,560 |
| SHAKE256-24 either profile | 153,600 | 480 | 80,064 |

Both nonce-dependent calls fit one padded 136-byte rate block apiece.
Use the [Keccak round equations](https://keccak.team/keccak_specs_summary.html)
and [RFC 9861](https://www.rfc-editor.org/rfc/rfc9861.html). Retain every
round boundary. Compute the linear map into a 1,600-bit scratch register
with CNOTs, write chi into a fresh state, add round constants and reverse
the linear scratch computation. Each chi output needs one AND implemented
by a Toffoli with a negated control. Serialize the five x positions and
parallelize across y and bit positions. With r rounds per call this charges
4r times 1,600 gates and 4r times five nonlinear layers including reversal.
Allocate 64 nonce wires, two input states and 2r output states. The output
of the second call stays available to an external predicate.

For the matrix, retain 64 sums of 14 bits each (maximum 14,400). For each
set coefficient bit a and each input bit b, conditionally increment the
sum starting at bit a+b. A suffix of k bits needs k−1 forward carries
and k−1 reverse carries. Flip bits high to low, clearing each carry before
changing its lower input. Reuse up to 13 wires of the idle linear scratch.
Copy bits 10–13 by XOR into the second input alongside the original stage
output. Reverse the additions after reversing the second call. The script
simulates the carry logic for patterned and all-maximum inputs on every row.
It counts round gates analytically and does not synthesize the full hash.

In this schedule the matrix uses about nine times the Toffoli count and
fewer wires. The depth gap is especially sensitive to serial additions.
Parallel rows, better constant multipliers, reversible state reuse and
alternative uncomputation schedules could change the ranking. The table
excludes Clifford depth, routing, comparison, phase marking, diffusion,
error correction, physical time and energy. It cannot establish a minimum
attack cost or justify a claim of quantum resistance. Before selection,
compare optimized circuits under equal wire budgets and include the full
search predicate and measured classical verification costs.

## One logical search iteration under a shared wire cap · 14 December 2026

The same script also models a phase oracle, hash reversal and
[diffusion](https://quantum.cloud.ibm.com/docs/en/api/qiskit/qiskit.circuit.library.grover_operator)
over the 64 nonce bits. Both designs have a budget of 80,064 logical wires.
The table reports actual allocation and Toffoli counts. The two depth
columns include the entire iteration with different comparison schedules.

| Profile | Wires | Serial comparator depth total | Tree comparator depth total | Tree total gates |
| --- | ---: | ---: | ---: | ---: |
| Matrix integer | 42,560 | 24,282 | 23,804 | 1,389,106 |
| Matrix Q64 | 42,560 | 24,978 | 24,500 | 1,394,930 |
| SHAKE256-24 either | 80,064 | 810 | 332 | 154,746 |

For both designs schedule chi output positions in three layers (0,2),
(1,3), (4). The matrix schedule runs 64 independent rows concurrently
and retains serial increments within each row. CNOT fanout into 63 clean
256-bit registers supplies separate controls. Reverse fanout after use.
Together with 64 carry banks of 13 bits, the first stage, sums and nonce,
this needs 38,720 wires while the second hash stage is idle. The second
stage can reuse those clean registers. Twice the slowest row depth replaces
twice the sum. The linear map scratch is also free during comparison.

For a fixed target, each bit produces a greater flag and an equality flag.
A high and low pair combine to (highGreater XOR (highEqual AND lowGreater),
highEqual AND lowEqual). Negating the final greater flag includes equality.
Apply Z and reverse the computation. A chain needs 510 Toffolis including
cleanup. The balanced tree uses 1,020 in 32 layers and 1,022 scratch wires.
Between Hadamard layers, a zero reflection uses 63 ANDs and their inverses
in 12 layers, up to global phase. The script checks all 65,536 eight-bit
pairs, 256 single-bit target boundaries and reflection cleanup.

These are feasible schedules in the logical model with free Clifford
operations and unrestricted connectivity. They do not predict elapsed
time, physical qubits or energy. A common cap does not imply either
schedule optimally uses its spare wires. Further work includes alternative
constant multipliers and compiled circuits with routing and error correction.

## Paired CPU and optional zone energy study · 14 December 2026

Run on a quiet machine with a release build. Set PULSEHASH_POWERCAP_ZONE
only to a readable Linux powercap zone directory covering the measured CPU.

```sh
cargo test --locked --release -p pulsedag-core --lib bench_paired_header_and_graph -- --ignored --nocapture --test-threads=1
```

The two Q64 mixed fixtures share a topology and spend schedule but carry
distinct chain IDs, proofs and targets derived by their own histories.
The benchmark constructs contexts before timing. Each round alternates
which design runs first. Two warmups precede 40 samples per profile.

- Header measures 128 passes over 32 headers including canonical preimage
  serialization and all nonce digest stages. It excludes target checking.
- Graph32 measures eight calls to the 32-block fixture verifier per batch.
  It includes envelope and reward checks, ancestry, PoW, retarget and scoring.
  Separate spend authorization, UTXO replay, disk and networking are excluded.

The reported median and nearest-rank p95 apply to batch averages in ns per
header or per graph. They are descriptive and carry no pass threshold.
CI archives lscpu and checks for a readable intel-rapl:0 zone. When available,
the median microjoules per unit cover the whole zone during the timed batch,
including background activity and timing overhead. All 40 counter deltas
must be positive. Missing reads, stalls or observed decreases suppress the
estimate. No rollover correction or idle subtraction is attempted. Confirm
CPU affinity, domain coverage and background load before comparing energy.
Absent telemetry gives no basis to infer joules from elapsed time.

## Concentration and changing capacity · 14 December 2026

Ten independent operators start with one unit of effective throughput each.
For 38 blocks one operator's rate becomes f, followed by 38 blocks at the
original rates. The control spreads the same aggregate capacity equally
among all ten. Each row is a hypothetical sensitivity case. No multiplier
comes from CPU timings, hardware prices or measured accelerator performance.

| Exclusive factor | Largest share | Top three | Sum of squared shares | First 38 mean intervals, min–max (ms) |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 10.00% | 30.00% | 0.1000 | 500–500 |
| 2 | 18.18% | 36.36% | 0.1074 | 455–537 |
| 4 | 30.77% | 46.15% | 0.1479 | 322–655 |
| 8 | 47.06% | 58.82% | 0.2526 | 216–789 |
| 16 | 64.00% | 72.00% | 0.4240 | 131–993 |

All operators use the same target and have equal eligibility per hit.
Expected work per second scales with rate times success probability times
credited work. The last two terms cancel when normalizing across operators
for either integer or Q64 credit. The distributed control therefore keeps
10% per operator throughout. At f=4, lowering only the faster operator's
relative credit to 75% gives 25%. Separately, aggregating four baseline
operators under one template coordinator gives that coordinator 40% of
job assignment while each owner retains 10% of capacity.

The single-spine model starts at 0x1d00ffff with 19 intervals of 500 ms.
For capacity C it floors 500,000,000 × 10/C × (initial target + 1)/(current
target + 1) to nanoseconds. Each new interval replaces the oldest. The
19-interval mean feeds the next compact target. Equal aggregate capacity
produces identical traces by construction. The Python study checks the
[380 pinned steps](fixtures/pulsehash_v1_1_capacity.json) and Rust replays
the supplied intervals through the dormant retarget function. At f=4,
after capacity returns to baseline, modeled intervals span 226–776 ms.
Test these transients with stochastic arrivals and multiparent propagation
before drawing conclusions about stability.

These shares describe expected work under the assumptions above. Actual
pool control, rents, rewards, blue/red selection and security thresholds
remain unmeasured. To distinguish designs, benchmark sustained nonce rates
with prehash reuse, energy and availability on comparable CPU, GPU and
specialized hardware. The paired header measurements alone cannot rank
concentration risk.

## Random arrivals and delayed parent views · 14 December 2026

Run the PQ-13 Python script and the Rust test
`arrival_views_match_q64_scoring_and_selected_retarget`. Ten simulated
miners immediately see their own blocks and receive others after a fixed
delay. Each builds on all locally visible tips. One exponential hazard
draw per discovery is integrated across intervening deliveries. The
producer draw is weighted by capacity times the local target probability.
A Q64, K=3 trial picks parents and colors. Ties use event IDs. Each local
target uses the selected spine padded with 500 ms intervals at startup.

Four paired seeds (0 through 3) give 304 arrivals per row. For 38 arrivals
the capacity of one miner rises fourfold or all ten receive the equivalent
aggregate increase. Capacity then returns to baseline for 38 arrivals.
An extra merge after delivery fixes a common observation point for colors.
It is excluded from counts. Blue counts include the selected spine.

| Delay | Access | Multiparent blocks | Final red blocks | Miner 0 share of early blue blocks |
| --- | --- | ---: | ---: | ---: |
| 0 ms | Shared | 0 | 0 | 16/152 |
| 0 ms | Exclusive | 0 | 0 | 42/152 |
| 100 ms | Shared | 66 | 3 | 16/152 |
| 100 ms | Exclusive | 57 | 3 | 42/152 |
| 500 ms | Shared | 245 | 112 | 13/125 |
| 500 ms | Exclusive | 240 | 101 | 41/129 |

Without delay, the largest within-run ratio of maximum to minimum per-block
integer work was 52.10. A constant-capacity control reached 47.53 with
the same set of seeds. These ranges alone cannot identify sustained
oscillations or attribute the variation to hardware. Test longer runs,
more seeds and alternative controller settings before proposing changes.

Rust checks all six seed-zero traces (462 rows including observation merges)
against dormant scoring and retarget code. The other seeds and steady
controls are Python sensitivity runs. These are abstract events with
synthetic IDs and no mined proofs, network traffic, payouts or admission.
A fixed delay and four seeds cannot estimate live red rates or pool shares.

## Paired damping study · 14 December 2026

Run `python3 scripts/pulsehash_pq13_study.py`. The extended Python model
uses seeds 0–31, ten miners and 228 discoveries per run. At discovery 77
one miner's capacity rises from 10 to 40 units (network 100 to 130). At
153 it returns to 10. The steady run keeps capacity at 100. Each pair uses
the same random draws and must agree throughout the 76-event warmup.
There are 576 runs and 131,328 discoveries excluding observation merges.

Divide the raw adjustment outside the existing deadband by D before
clamping. D=2 is the existing study rule. D=4 and D=8 are offline variants
with the same window, rounding and bounds. All runs use Q64 and K=3.

| Delay ms | D | Work span | Steady span | Returns /32 | Arrival of return | Red /7296 | Final gap ms |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 0 | 2 | 101.190 | 91.902 | 16 | 24.5 | 0 | 558.80 |
| 0 | 4 | 14.732 | 11.821 | 32 | 12.5 | 0 | 584.72 |
| 0 | 8 | 3.310 | 3.113 | 32 | 21 | 0 | 560.27 |
| 100 | 2 | 74.751 | 58.987 | 8 | 17.5 | 453 | 379.26 |
| 100 | 4 | 8.520 | 7.171 | 25 | 20 | 26 | 454.30 |
| 100 | 8 | 2.853 | 2.664 | 32 | 25 | 8 | 451.78 |
| 500 | 2 | 37.036 | 20.296 | 3 | 40 | 3487 | 115.85 |
| 500 | 4 | 6.274 | 2.678 | 21 | 33 | 2399 | 200.83 |
| 500 | 8 | 1.753 | 1.509 | 12 | 59.5 | 1918 | 234.76 |

Span is the median within-run maximum/minimum integer work ratio after
warmup. A return ends the first five consecutive discoveries after removal
within 10% of the paired steady run's work at matching event indices.
The arrival column is the median completion index among successes only.
Failures remain censored at 76 arrivals. This measures proximity to a noisy
control, not settling at equilibrium. Red counts cover all pulse-run
discoveries including warmup. Final gap is the median run-average network
interarrival time over the last 76 discoveries, distinct from selected
spine cadence. The controller samples the latter.

Keep both alternatives for further testing. D=8 reduces work spread and
red counts here, while D=4 returns more often at 500 ms. Check selected
spine cadence, elapsed-time recovery, variable propagation and independent
seeds before proposing any policy. The Rust regression still covers only
the original six D=2 traces. No new rule is active.

## Variable delay and elapsed return · 14 December 2026

The Python study holds out seeds 32–63. Each discovery gets an independent
uniform integer delay in nanoseconds within ±50% of the nominal delay,
using a separate random stream. Delivery to all other miners is simultaneous
and FIFO. Earlier queued blocks can delay later ones. Keep the 76/76/76
schedule and paired steady controls above. The six settings total 384 runs
and 87,552 discoveries, excluding observation merges.

Align clocks at discovery 152 in each run. Compare the work of the most
recent discovery in each stream at every change. Return requires staying
within 10% of the steady value for 2.5 uninterrupted seconds. Stop at the
earlier last discovery. This proxy can also hold across long quiet gaps.
Spine gap is the mean between consecutive selected ancestors discovered
after the pulse, excluding the observation merge. The table gives medians
across seeds except that return times include only successful runs.

| Nominal delay | D | Spine gap ms | Reds /7296 | Returns /32 | Return s | Shared observation s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 100 ms | 2 | 544.54 | 471 | 7 | 11.25 | 23.86 |
| 100 ms | 4 | 558.69 | 34 | 14 | 17.61 | 32.91 |
| 100 ms | 8 | 544.42 | 10 | 30 | 20.01 | 32.67 |
| 500 ms | 2 | 589.58 | 3682 | 1 | 8.78 | 9.15 |
| 500 ms | 4 | 616.58 | 2604 | 3 | 10.67 | 12.04 |
| 500 ms | 8 | 615.79 | 2101 | 3 | 15.29 | 11.14 |

At higher delays the observation windows shrink. A successful subset can
have a longer median return than the overall median observation window.
Compare fixed time horizons before interpreting censored outcomes. D=8
reduces red counts here but the high-delay return data support no selection.

Rust independently replays six shorter seed-32 traces (38/38/38 plus one
observation merge each) using the existing Q64 scorer and a test-only
adjustment function. D=2 must also match the dormant rule. The 690 rows
check selected parents, scores, work and target calculations. Timing,
delivery and the longer holdout statistics remain Python simulations.

## Thirty seconds after capacity removal · 14 December 2026

Seeds 64–79 compare the shared FIFO delivery model with a direct broadcast
to each of ten miners. Each recipient draws its own transit time per block
within ±50% of nominal delay. A block enters its local DAG when it and all
parents are available. The producer sees its block immediately. Independent
blocks can arrive in either order. The shared FIFO control uses one arrival
time per block for all remote miners.

Warmup and pulse each last 76 discoveries. Every pulse run and matched
steady run then continues for exactly 30 simulated seconds after discovery
152. Recovery uses the previous 10% work band and 2.5-second dwell, including
quiet intervals through the endpoint. The observation merge uses the blocks
discovered by that deadline. Six short peer traces contribute 286 rows to
the Rust scoring and retarget replay. Python checks the delivery schedule
and full-horizon statistics. Run the existing PQ-13 study command.

| Delay ms | Divisor | Shared returns by 10 / 30 s | Per-peer returns by 10 / 30 s | Per-peer spine gap ms |
| ---: | ---: | ---: | ---: | ---: |
| 100 | 2 | 0 / 4 | 1 / 3 | 536.83 |
| 100 | 4 | 2 / 3 | 2 / 5 | 557.29 |
| 100 | 8 | 9 / 13 | 9 / 13 | 541.23 |
| 500 | 2 | 1 / 1 | 0 / 0 | 493.18 |
| 500 | 4 | 1 / 2 | 4 / 6 | 526.46 |
| 500 | 8 | 0 / 10 | 0 / 12 | 549.93 |

Each count is out of 16 seeds. Spine gap is the median of the run means
on selected post-pulse ancestry. At 500 ms with per-peer delivery D=4
returned earlier in four trials. D=8 had more returns by 30 seconds and a
longer median spine gap. The comparison covers synthetic direct broadcasts
and a work-based recovery criterion. Multi-hop gossip, measured network
latencies and independent hardware tests remain open for selection.

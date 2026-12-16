# PulseHash mixed-target fork and replay study

**Decision proposed for review.** Preserve 64 fractional bits in each trial work credit
for the next comparison. This distinguishes the two paths in #1628 with integer arithmetic.
It changes which histories satisfy expected difficulty, so adopting it would require
an explicit consensus decision and a distinct configuration commitment. Selection remains open.

The baseline is [#1709](https://github.com/AuriaLABS/PulseDAG/pull/1709) at
`361c9a27985a538dfcca1c69160f0ddfa704556a`. The dormant entry point still authenticates
all ancestry through the existing verifier and uses its original integer work rule.
The private scoring function is shared with the test. Only test code supplies the
experimental weights or verifies PulseHash headers. No runtime engine or fallback is added.

## Why this matters

At the study PoW limit a 250 ms observed interval increases expected work from about
2.0 to 2.5. Flooring each block separately awards both blocks two units. In this example
score and height also match, so the smaller block ID wins the tie. Both algorithms
happen to favor the 500 ms tip on this fixture. A different hash could reverse that tie.

| Work credited per block | 250 ms branch | 500 ms branch | Selected spacing | Required merge bits |
| --- | ---: | ---: | ---: | --- |
| floor(2^256 / (T+1)) | 4 | 4 | 500 ms | 0x207fffff |
| floor(2^320 / (T+1)), displayed in units of 2^64 | 4.50000076 | 4.00000048 | 250 ms | 0x2051eb84 |

Both branches start at the same unmined genesis and contain two blocks each.
The 250 ms branch has a **harder second target**. Spacing itself is never used as
a priority key. Once a parent wins, the existing v3 retarget arithmetic uses its
history to set the merge target. Replaying a corpus under the other weight rule
must therefore fail the expected-bits check even though each proof still meets its
own declared target. This finding concerns a trial policy, with no demonstrated exploit.

For n credited blocks the deficit from the exact sum is less than n / 2^64 work units
after normalization. The smallest allowed target is 1, so a scaled credit is at most
2^319. At the 128-header study budget the sum fits in 327 bits. The implementation uses
checked 512-bit addition and unsigned division. The bound does not eliminate every
possible tie. The existing deterministic tie rules are retained. The extra 64 division
steps are per credited block, outside nonce search. End-to-end overhead is unmeasured.

## A reversal without a tie

Extend the 250 ms path to five headers and the 500 ms path to eight. Use the same
genesis, retarget function and trial K=3 as before. Each block on either path is
incomparable to every block on the other path. Both paths exceed K. At the join
the entire non-selected path is red and contributes neither score nor work.
Every side proof and expected target still has to verify.

| Credit rule | Five fast blocks | Eight regular blocks | Selected length | Reds | Merge score | Merge bits |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| Integer | 14 | 16 | 8 | 5 | 9 | 0x207fffff |
| 64 fractional bits, normalized | 16.41406770 | 16.00000191 | 5 | 8 | 6 | 0x2029f169 |

The fast branch receives integer credits 2, 2, 3, 3, 4. The regular branch gets
eight times 2. Both inequalities are strict. Changing a hash tie-break cannot fix
this reversal. With scaled credit, the selected parent has height 5 while the
other parent has height 8. The merge has height 9 under either rule. Its committed
blue score now depends on the weight rule, so replay with the opposite rule fails
at scoring before the retarget check. Template construction must derive height from
all parents and derive the difficulty window along the selected path.

## How much precision is needed?

Under the current canonical compact encoding, **22 fractional bits suffice to
distinguish every individual target**. This bound depends on the present PoW limit.
For any two valid targets A < B, the 23-bit mantissa implies
`B − A >= B / 2^23`. Within one exponent this follows from a single mantissa step.
At an exponent change, the last lower mantissa is 0x7fffff and the next is
0x008000 with a factor of 256, giving the same relative bound. Small integral
targets up to 0x7fffff differ by at least 1.

With `W(T) = 2^256 / (T+1)`, the limit ensures W(B) > 2. Since A+1 <= B,
`W(A) − W(B) = W(B) × (B−A)/(A+1) > 2^−22`. Scaling by 2^22 before flooring thus
separates adjacent targets. With 21 bits, 0x207ffffe and 0x207ffffd both yield
4,194,305 units. The Python check exercises that counterexample and 31 boundary pairs.

**Sums can still tie.** Let q(i) be the scaled 64-bit-fraction credit for
compact bits `0x207ffff8 − i`. Both q(0)+3q(2) and 3q(1)+q(3) equal
147574119715634675930. The second exact rational sum is slightly larger.
Both implementations check the tie. Only Python computes the exact fractions.
These are mathematical sums of canonical credits, without any assertion that
the four-target sequences are reachable under the retarget policy. Retain the
deterministic tie rule. The 64-bit study uses one extra limb to reduce cumulative
rounding error. It establishes no universal minimum for cumulative comparisons.

## Eight reproducible cases

- The matrix candidate uses the [identity study](POW_PULSEHASH_IDENTITY_STUDY.md)
  row 0. The comparison uses the full-round matrix-free SHAKE256 framing from #1705.
  Its provisional algorithm digest is SHA-256 of the literal ASCII
  `PulseDAG/PulseHash/round-study/v1/SHAKE256-24`. This is a control identifier.
  The two weight variants deliberately hold each algorithm's identity fixed so the
  same fork prefix can be examined. Never ship both semantics under the same ID.
- Each case contains 32 post-genesis headers. The short paths join at height 3, then
  27 single-parent descendants follow at 500 ms spacing. Both side blocks are blue.
  Final height is 30 and score is 32. The longer paths join at height 9, followed
  by 18 descendants for a final height of 27 and score of 27 or 24. Empty roots
  are retained from genesis. No transactions or rewards are replayed.
- [Python](../scripts/pulsehash_fork_study.py) derives exact target credits with
  arbitrary-precision integers and bounds rounding against rational arithmetic.
  Its known topology uses the mean selected interval over up to 20 newest samples.
  It records the first valid nonce below 1024, plus a SHA-256 transcript of the
  32 successive raw block ID and digest pairs in construction order.
- [Rust](../crates/pulsedag-core/src/native_ghostdag_policy_candidate_v3/pow_pulsehash_v1_fork_study.rs)
  rebuilds headers, verifies all proofs, checks linkage and derives the full
  trial metadata. It validates expected bits on each selected history, checks the
  merge order and credits, serializes and reloads the first 16 headers, and compares
  reversed delivery with the original result. It rejects missing ancestry, duplicate
  headers, failed side proofs, foreign-domain replay and swapped weight rules.
- This is offline header reconstruction. It does not exercise a live daemon, a
  signed checkpoint, P2P transfer, RocksDB restore, pruning or monetary replay.
  Existing node and miner smoke tests still use the existing engine.

## Reproduction

```sh
python3 scripts/pulsehash_fork_study.py
python3 -O scripts/pulsehash_fork_study.py
python3 scripts/pulsehash_fork_study.py --emit | diff -u docs/fixtures/pulsehash_v1_1_forks.json -
cargo test --locked -p pulsedag-core --lib pow_pulsehash_v1
```

Before selection, measure scoring overhead and compare more fork shapes, including
mixed blue/red merge sets, long mixed-difficulty histories and higher bootstrap difficulty.
Bind any approved work rule to the versioned identity before generating release
fixtures. Independent replay of full blocks under the selected proof remains open.

# PulseHash mixed merges and hybrid checkpoint replay

Research for #1628, stacked on [#1710](https://github.com/AuriaLABS/PulseDAG/pull/1710)
at `8f980c7ba3ec7b309160cfb45556d66e35e7a038`. The existing dormant GD-08 kernel
shares its private role assignment and ordering steps with the test. Its public
entry points retain full native proof verification. The study bridge is test-only.
This experiment tests consistency across implementations and architectures.
KHeavyHash, the live miner, wallets, daemons and network configuration are unchanged.

## Decision under study

Give each work policy a separate identity. In [the previous experiment](POW_PULSEHASH_FORK_STUDY.md)
the proof domain stayed fixed across weight rules to isolate rounding. Here changing
precision changes the genesis ID, proof preimages, transaction signatures, state roots
and checkpoint pins. A tie may break differently just from changing the domain.
Do not infer that either rule or proof design is approved.

The test uses the [existing pre-genesis recipe](POW_PULSEHASH_IDENTITY_STUDY.md),
the two [fork study proof identifiers](POW_PULSEHASH_FORK_STUDY.md) and a new config.
Hash the following bytes in order with SHA-256. The network label is `study-testnet`.

| Component | Encoding |
| --- | --- |
| Domain separator | ASCII `PulseDAG/PulseHash/fork-config/v2` without a terminator |
| Base config | All 70 bytes of study config v1, including its domain and trial K=3 |
| Work policy | SHA-256 of [the profile](fixtures/pulsehash_v1_1_work_profile.txt) including the final LF after replacing CRLF with LF |
| Precision | One unsigned byte, 0 or 64 |
| Opening view | 32 raw bytes of the synthetic spend-only UTXO root |

This is a fixed fixture schema. The caller chooses one local configuration before
reading any block. No peer can request a precision or select a proof verifier.
The checkpoint key and expected payload come from separate, fixed test inputs.
Production configuration ownership, key distribution and activation remain open.

## Why the two reds matter

Use one-based build positions. Blocks 1–2 and 3–4 extend genesis at 250 and 500 ms
respectively. They join at 5. Blocks 6–7 extend 2 and block 8 extends genesis.
Block 9 has direct parents 5, 7 and 8. Blocks 10–32 form a single linear suffix.

| At block 9 | Role | Check |
| --- | --- | --- |
| 5 | Selected parent | Both initial branches are already blue in its past |
| 6 | Merge blue | Incomparable to 3, 4 and 5, exactly K |
| 7 | Merge red | Also incomparable to three blues. Adding it would raise the counts of 3 and 4 to four |
| 8 | Merge red | Incomparable to six existing non-genesis blues, above K |

Python recomputes every pairwise count after each tentative inclusion. Rust exercises
the private scoring path with incremental counts. Neither red contributes work. Both
still require a valid body, proof and expected target. All four histories end at
height 28 with blue score 30. The integer totals are 63, and the 64-bit fractional
totals are 1218173033197352297943 in scaled units (about 66.03729 normalized).
These numbers describe this graph only.

## Signed data and boundaries

Each post-genesis block is a native v3 envelope with a D8 zero-amount claim.
The zero-allocation genesis stays unmined. A synthetic external view has one
100-unit non-coinbase output at height zero. No block issues that balance.
Three self-transfers at positions 10, 17 and 32 each pay one unit. Every spend
uses Ed25519 and ML-DSA-65 over the D9 message. Check the witness commitments,
ownership, input values, signatures and post-state roots. The final output has 97 units.
This tests spend replay only. Fees are counted without distributing them.
The fixture has no competing spends, reward settlement or maturity rules.

The checkpoint covers the first 16 envelopes, ending at height 12 and score 14.
Its signed payload binds the local chain, genesis, checkpoint and selected tip,
snapshot digest, GD-08 order digest, spend-state root and position. The effective
chain ID already commits to configuration. Preserve the existing meaning of
`consensus_digest` as the order digest. Python infers slots from earliest spine
inclusion. Rust uses the native GD-08 kernel with replayed trial metadata. Compare
the two order digests at positions 16 and 32. Even if both signatures and the
expected payload are replaced, substituting a configuration hash for the order,
a different state root or a changed score must fail replay. The snapshot is a
compact JSON array in Rust field order, used only to compare exact test bytes.
The bounded hybrid reader verifies both signatures and retains the actual stream.
Rebuild the prefix from those bytes, compare its view to the pin, receive the linear
suffix in reverse, sort it by height and validate the graph again. Compare every
derived metadata entry and the final UTXO map against uninterrupted replay.

Claim nonces mark fixture positions only. The graph and spend schedule are explicitly
checked. State reconstruction starts from the external opening and needs the full
prefix. No arbitrary DAG ordering, snapshot-only restore, pruning, RocksDB, P2P,
production trust anchor, launch authority or general post-quantum security follows.

## Red eligibility with matched target work

The [clock comparison](../scripts/pulsehash_d8_red_clocks.py) uses the
empty genesis of the D=8 atomic study, K=3 and claim-only bodies. First it
varies the number of siblings from 1 through 31 and joins each group. Up
to four siblings are blue. Width five reproduces the original six bodies.

The next four DAGs each contain 32 blocks after genesis. The first four
layers contain 4, 4, 4 and 2 blocks. Eighteen single children follow.
By default each block references the entire preceding layer. At a split
layer each child references only its corresponding parent. This changes
the edges while preserving every height, timestamp and target. The first
four intervals are 500 ms each and the rest are 250 ms each. The last
target is `0x202e6684` after D=8 adjustment.

| Split layers | Red blocks | Eligible positions | Issued atoms, selected and blue | Issued atoms, all |
| --- | ---: | ---: | ---: | ---: |
| None | 0 | 32 | 11,721,500,713 | 11,721,500,713 |
| 2 | 4 | 28 | 10,256,313,124 | 11,721,500,713 |
| 3 | 4 | 28 | 10,256,313,124 | 11,721,500,713 |
| 2 and 3 | 6 | 26 | 9,523,719,330 | 11,721,500,713 |

Each graph sums to 1,571,409,951,762,441,756,056 Q64 units of target
work across all non-genesis headers. Credited blue work varies. Counting
all positions makes issuance invariant to the edges here, but allows a red
block to advance the clock. Counting selected and blue positions removes
that credit and makes issuance depend on connectivity. All atoms remain
reserved. These synthetic timestamps do not measure arrival rates, elapsed
mining time or energy. Red spend eligibility, fees, finality and the clock
remain separate policy decisions.

Run the Python generator and the exact Rust test from the repository root.
Rust replays the headers in both input orders, validates the bodies and
checks the order digest, red IDs, blue work, reserves and both schedules.

```sh
scratch=$(mktemp -d)
export PULSEDAG_RED_CLOCK_EXCHANGE="$scratch/clocks.json"
python3 scripts/pulsehash_d8_red_clocks.py "$PULSEDAG_RED_CLOCK_EXCHANGE"
cargo test --locked -p pulsedag-core --features pulsehash-study --lib \
  native_gd08_hybrid_ordinary_trial_v3::pulsehash::matched_work_red_clocks \
  -- --ignored --exact
```

## Reproduction

The [Python program](../scripts/pulsehash_mixed_study.py) needs only the standard
library for its portable check. This mode consumes the pinned address, signed
transaction ID pairs, snapshot digest and signature digest. It rebuilds the
retargets, reward claims, witness roots, state hashes, PoW and GHOSTDAG metadata.
The [Rust tests](../crates/pulsedag-core/src/native_ghostdag_policy_candidate_v3/pow_pulsehash_v1_fork_study/mixed.rs)
regenerate both key pairs and the signatures, check [the pins](fixtures/pulsehash_v1_1_mixed.json)
and verify the full graph. The negative tests include altered checkpoint bytes,
rollback, either signature component, a changed policy and freshly mined terminal
headers carrying invalid hybrid spends or a false state root.

```sh
python3 scripts/pulsehash_mixed_study.py
cargo test --locked -p pulsedag-core --lib pow_pulsehash_v1
cargo test --locked --release -p pulsedag-core --lib bench_mixed_fork_scoring -- --ignored --nocapture --test-threads=1
```

For independent regeneration use OpenSSL 3.5 with ML-DSA-65 enabled. The script
uses public constant seeds exclusively. Each pair uses a repeated byte for Ed25519
and another for ML-DSA-65, respectively (17,35) for spends and (49,69) for checkpoints.
ML-DSA uses deterministic signing and the empty context. Only the compact reference
values are committed. No real credentials or network access are needed.

```sh
python3 scripts/pulsehash_mixed_study.py --emit | diff -u docs/fixtures/pulsehash_v1_1_mixed.json -
```

The optional CPU measurement alternates nine batches of 64 scoring calls per rule
on the same graph. It includes ordered ID copying and map allocation. It excludes
mining, proof checks, signatures, disk, network and retarget verification. Running
the alternate scorer for timing grants no admission under that rule. Physical energy,
GPU behavior, network capacity and security margins require separate evidence.

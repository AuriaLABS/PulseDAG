# PulseHash v1.1 — POW-01 candidate (#1628)

Status: **OWNER-SELECTED FOR CANONICAL REPLACEMENT; INACTIVE IN PUBLIC CONSENSUS.** Reference code: `crates/pulsedag-core/src/pow_pulsehash_v1.rs`.
The 2026-12-16 owner decision selects matrix v1.1 with Q64 work and D=8 damping. The [selection review](POW_PULSEHASH_SELECTION_REVIEW.md) is authoritative for the selected study profile, pins and outstanding acceptance. Offline CPU, daemon, wallet and RPC adapters are integrated; #1752 adds opt-in header verification. Canonical consensus/monetary/storage callers, authenticated public identity and live RPC admission remain pending. No legacy fallback is permitted in the first public network.
This document is the Claude-side deliverable under the POW-01 split in
`docs/NATIVE_POW_REPLACEMENT_PLAN.md` (PR #1629): candidate reference,
cryptographic rationale and benchmarks. Independent vectors, integration and CI are out of scope here.

## Owner objectives (2026-12-05)

1. Very cheap verification (500 ms cadence, header-first recovery, DoS on invalid headers).
2. Low energy per hash.

ASIC resistance and CPU fairness were explicitly not selected as objectives.

## No new cryptographic primitive

PulseHash introduces a new *construction*, not a new primitive:

- every hash is TurboSHAKE256 (Keccak-p[1600,12]), IRTF RFC 9861, with distinct domain bytes;
- xoshiro256++ is used only to expand a public seed into a public matrix (no secrecy required);
- the work core is an integer 64x64 4-bit matrix-vector product, as in kHeavyHash.

Owner selection has occurred; outstanding technical review and reproducible security evidence are still required. External review timing is governed by #1628; no human audit or security certification is implied.

## Algorithm identity

| Item | Value |
| --- | --- |
| Algorithm ID | `pulsehash-v1.1` (`PULSEHASH_V1_NAME`) |
| Permutation | Keccak-p[1600, 12] via TurboSHAKE256, rate 136 bytes |
| Domain bytes | `0x10` matrix seed, `0x11` prehash, `0x12` nonce hash, `0x13` final |
| Matrix label | `PulseDAG/PulseHash/v1.1/matrix` |
| Nonce | `u64`, little-endian |
| Digest | 32 bytes, compared to the target as a 256-bit **big-endian** integer (byte 0 most significant), i.e. existing `compare_pow_hash_to_target(hash, target)`: `hash <= target` lexicographically |

## Specification

```text
seed   = TS256(0x10, "PulseDAG/PulseHash/v1.1/matrix" || u32le(len(chain_id)) || chain_id, 32)
M      = first 64x64 matrix with rank 64 over GF(65521), drawn from xoshiro256++(seed):
         state lanes = seed as 4 x u64le; each output u64 gives 16 entries, low nibble first,
         row-major; all-zero state replaced by s0 = 1; at most 16 draws, otherwise
         construction fails (never observed: every pinned chain id succeeds on draw 1)
P      = TS256(0x11, pre_pow_bytes, 32)               pre_pow_bytes = canonical_mining_preimage_bytes_v3
S      = TS256(0x12, P || u64le(nonce), 32)
v_j    = nibbles of S, high nibble of each byte first (64 values, 0..=15)
w_i    = (sum_j M[i][j] * v_j) >> 10                   (max 64*225 = 14400, so 0..=14)
X_k    = ((w_{2k} << 4) | w_{2k+1}) XOR S_k            k = 0..31
digest = TS256(0x13, X, 32)
```

## Genesis / chain binding (noncircular)

- The matrix seed depends only on `chain_id` (1 to 64 ASCII bytes from `[A-Za-z0-9._:-]`), which is fixed
  before genesis exists. The chain context is built once from the locally pinned identity and is never
  rebuilt from peer data; construction fails closed on an invalid id or after 16 singular draws.
- `pre_pow_bytes` already binds `chain_id`, parents, roots, timestamp, difficulty, blue score and height.
- A nonce tested on another chain has a different matrix and prehash; under an ideal independent hash
  model its chance of meeting that chain's target is `(target + 1) / 2^256`. The same nonce can
  meet a high target on two chains. This is a model, not a proof of independence. Deterministic cross-network rejection comes from ancestry (see
  *Chain identity* below), not from PoW.
- `chain_id` alone does not distinguish two genesis or configuration identities that share it; that
  separation also comes from the chain-bound genesis and ancestry, and is an open freeze item.
- The dormant genesis is deterministic and unmined. The [identity study](POW_PULSEHASH_IDENTITY_STUDY.md) commits its recipe before computing the final hash.

## Why one matrix per chain (v1 to v1.1)

v1 rotated the matrix every 2^16 blue score. The epoch came from the header's *claimed* blue score,
so a peer could force matrix rebuilds (~0.23 ms each) before GHOSTDAG checks; rotation served
neither objective. v1.1 builds the matrix once at startup.

## Benchmarks (one CPU core, release, same machine; three runs)

| Measure | PulseHash v1.1 | KHeavyHash (current) |
| --- | --- | --- |
| Mining, ns per hash | ~450 | ~725 |
| Verifying one header, ns | ~630 | ~31,000–34,000 |
| Matrix build, once at startup | ~0.23 ms | per header |
| Hybrid Ed25519 + ML-DSA-65 verify (reference) | ~177,000 ns | — |

Context: at 2 blocks/s, one year is ~63 M headers: ~36 min per core of PoW checks with KHeavyHash,
~41 s with PulseHash. Invalid-header DoS cost drops from ~227 ns to ~4 ns per received byte (150-byte
header). In steady state, hybrid signature verification dominates validation either way.

CPU time is an energy proxy only; no power measurement was made. Network-wide energy is set by
economics (reward x price), not by hash efficiency.

## What the matrix costs (controls, #1631 review)

`bench_pulsehash_matrix_cost_against_controls` (ignored test, release) times three modes built from the
same Keccak-p[1600,12], absorb and squeeze code in this module, so the only difference between B and C is
the matrix product and XOR. A and B are diagnostic controls, not protocol algorithms.

- **A**: `S = TS256(0x12, P || nonce)` only (1 permutation).
- **B**: `TS256(0x13, S)` (2 permutations, no matrix).
- **C**: PulseHash v1.1 (2 permutations plus the 64x64 4-bit matrix product and XOR).

The test `matrix_controls_share_the_nonce_stage_and_differ_only_by_the_matrix` checks A and B against
the `sha3` crate's TurboSHAKE256 and that C differs from B. Rounds alternate the order of the modes and
report medians. Benchmarks run one at a time (`--test-threads=1`, also in the workflow); all runs below did.

| Run (2026-12-08, Xeon @ 2.1 GHz, 2 vCPU shared, Rust stable) | C/B mining | C/A mining | matrix + XOR | C/B verify (prehash + 1 nonce) |
| --- | --- | --- | --- | --- |
| baseline x86-64, 3 runs | 1.45x to 1.59x | 2.72x to 3.16x | ~190 to ~260 ns/hash, 31 to 37 % of C | 1.14x to 1.48x |
| `-C target-cpu=native` (AVX-512 host), 2 runs | 1.25x to 1.27x | 2.51x to 2.62x | ~200 to ~220 ns/hash, 20 to 21 % of C | 1.14x to 1.15x |

An independent C control written from this document (ChatGPT, #1631, GCC 14 `-O3 -march=native`) measured
C/B = 1.575x and ~288 ns/hash for the matrix: the same picture. Absolute times on this shared host vary
by up to 2x between runs, so only ratios within one run are meaningful.

**Reading against the owner objectives.**

- **Cheap verification:** the matrix adds ~15 to 50 % to one header check. Both forms stay far below
  KHeavyHash (~40 to 60 us) and below hybrid signature verification (~177 us), which dominates.
- **Energy:** the matrix makes each hash ~1.3x to 1.6x more expensive in CPU time, but network energy is
  set by economics (reward x price), not by the cost of one hash: difficulty absorbs any per-hash change.
  The effect on network energy is unknown. Removing the matrix reduces measured CPU time for
  verification and removes the 4-bit matrix and quantization from the cryptanalysis surface (#1631 review item 3).
- **What the matrix does not buy:** ASIC resistance and CPU fairness, the only usual reasons for a
  matrix stage, were explicitly not selected as objectives.

So a two-stage TurboSHAKE256 without the matrix (control B) would meet both stated objectives at least as well
as v1.1. Changing the algorithm is an owner decision. This section only records the measured cost.

**Energy was not measured.** Neither this container nor GitHub-hosted runners expose RAPL or any power
counter, so every number here is CPU time, an energy proxy at fixed frequency. A real measurement needs
bare-metal hardware, for example `perf stat -e power/energy-pkg/` over a fixed number of hashes per mode,
idle-subtracted, on x86-64 and ARM64. That is open, with owner hardware.

## Statistical checks

16,777,216 nonces: share of digests meeting 8/12/16/20-bit difficulty within -1.8..+0.8 sigma of
expectation; last-byte chi-squared 234.7 (255 d.o.f.).

## Reference vectors (self-generated pins, `pre_pow_bytes = "PulseDAG:PulseHash:v1:test-preimage"`)

| chain_id | nonce | digest |
| --- | --- | --- |
| `pulsedag-v3-pulsehash-test` | 0 | `0e90241551db24aaa9f147cb0f7f824c89abecc3f60ebf6e0dd8b097da289758` |
| `pulsedag-v3-pulsehash-test` | 18446744073709551615 | `5dc56fea9215c6519069b8e657de330475266c5c74d86d36c4adb9a24e0d419f` |
| `pulsedag-other` | 42 | `eed3db4b8646808ecd30d9a27f18cf1c64e1ce11d2aa8f3b3067b52af31b5ed9` |

`scripts/pulsehash_v1_1_oracle.py` is an independent pure-Python implementation written from
this document (own Keccak-p[1600,12] and TurboSHAKE256, no shared code). It reproduces the three
pins above and generated the ten golden algorithm vectors in
`docs/fixtures/pulsehash_v1_1_vectors.json` (empty, 135/136/300-byte preimages across the
TurboSHAKE rate boundary, max nonce, nonce bit flip, other chain, length-prefixed chain ids).
The Rust test `matches_independent_python_oracle_vectors` checks all ten. The oracle also checks
its TurboSHAKE256 core against the RFC 9861 test vector:

```sh
python3 scripts/pulsehash_v1_1_oracle.py --self-test docs/fixtures/pulsehash_v1_1_vectors.json
```

These are algorithm vectors. Consensus vectors are separate:
`docs/fixtures/pulsehash_v1_1_consensus_vectors.json` (9 cases, generated with
`--generate-consensus`) combine the repository's independent Python v3 header encoder, the PulseHash
digest and the big-endian target comparison: valid work, target boundary (equal accepts, minus one
rejects), mutated nonce / merkle root / timestamp, swapped parent order, other chain, and work that is
valid under native KHeavyHash but rejected here. The Rust test `matches_independent_consensus_vectors`
runs them through the node's own shape gate, `canonical_mining_preimage_bytes_v3` and
`compare_pow_hash_to_target`.

```sh
python3 scripts/pulsehash_v1_1_oracle.py --consensus-self-test docs/fixtures/pulsehash_v1_1_consensus_vectors.json
```

The consensus vectors above impose an explicit target, so they test the digest and comparator in
isolation, not difficulty encoding. `docs/fixtures/pulsehash_v1_1_bits_vectors.json`
(`--generate-bits`) covers the real path **header difficulty bits -> target -> validation** with the
node rules (pow limit `0x207fffff`, minimum target `0x01010000`, canonical encoding required):
valid and insufficient work at the pow limit and at harder bits `0x1f7fffff`, and rejection before
hashing for a sign-bit mantissa, an exponent-33 alias, the legacy-difficulty path and a zero target.
With 3-byte mantissas no canonical encoding exceeds the pow limit, and only a zero target falls
below the minimum, so both bounds are enforced through canonicality. The Rust test
`matches_independent_bits_and_identity_vectors` runs them through `validate_v3_pow_target`,
`target_from_bits` and `v3_pow_preimage_bytes`.

**Chain identity.** The same fixture holds work that meets the pow-limit target on two chains. PoW
binds the chain only probabilistically (the chain id is in the preimage and the matrix seed);
this is also true of KHeavyHash. Deterministic cross-network rejection comes from ancestry: the v3
block hash is chain-bound (`compute_block_hash_v3`), so parents and genesis never resolve on another
chain. The vector pins both digests and both block hashes.

```sh
python3 scripts/pulsehash_v1_1_oracle.py --bits-self-test docs/fixtures/pulsehash_v1_1_bits_vectors.json
```

`.github/workflows/pow-pulsehash-candidate.yml` runs all three oracles, the Rust tests and the benchmark on
x86-64 and ARM64 runners and archives the output.

## Selected work and retarget integration (2026-12-17)

The proof bytes remain the matrix v1.1 study profile; the selected Q64 credit and damping are pinned separately in [D=8 work rules](fixtures/pulsehash_v1_1_work_profile_d8.txt). Q64 work uses checked 512-bit accumulation and exact compact-target arithmetic. D=8 dampens the adjustment outside the neutral band, targeting 500 ms over up to 20 selected ancestors. Trial K and study identities are not approved production constants. See the [replacement plan](NATIVE_POW_REPLACEMENT_PLAN.md), [GD-08 freeze RFC](NATIVE_V3_GHOSTDAG_POLICY_FREEZE_RFC.md) and [draft whitepaper](WHITEPAPER_DRAFT.md).

## Known trade-offs and open items

- Favors efficient specialized hardware long term; CPU competitiveness is strongest at launch only.
- Availability and concentration of specialized hardware and rented hash power remain unmeasured.
- Quantum search (PQ-13): Grover gives the same quadratic speedup for any hash-based PoW; no claim made.
- Open: completion of cross-implementation review and internal findings closure; deferred external review per #1628; GPU kernels and physical measurements; canonical work/blue-work, retarget, monetary and accepted-state integration per POW-01. The historical CPU timings above do not establish energy savings or network throughput.

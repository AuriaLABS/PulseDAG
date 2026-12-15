# PulseHash candidate selection review

Status: experimental. The last implementation reviewed here is [#1725](https://github.com/AuriaLABS/PulseDAG/pull/1725) at `0a1c4403b921`. The selection record in [#1628](https://github.com/AuriaLABS/PulseDAG/issues/1628) remains open. The release decision belongs to [#781](https://github.com/AuriaLABS/PulseDAG/issues/781).

## Rules reproduced in the offline implementations

Both studies serialize the bounded v3 header under the effective chain ID. Omit the nonce field entirely from the proof preimage. Supply the nonce as eight little-endian bytes at the second hash stage. Compare the unsigned 32-byte big-endian digest to the target, accepting equality. Independently derive the exact canonical expected bits from validated ancestry. The block ID is SHA-256 of the full canonical header, including the nonce.

| Proof under review | Reproducible definition | What the existing algorithm identifier commits to |
| --- | --- | --- |
| Matrix v1.1 | Domain-separated TurboSHAKE256, a public 64 × 64 matrix derived from the effective ID, up to 16 draws, exact integer mixing, 32-byte final digest. | SHA-256 of the complete [ASCII study profile](fixtures/pulsehash_v1_1_study_spec.txt), with CRLF normalized to LF and the final LF included. |
| Matrix-free SHAKE256-24 | Let H(t,m) be 32 bytes of SHAKE256 over ASCII `PulseDAG/PulseHash/round-study/v1`, one tag byte t, then m. Compute P = H(1,preimage), S = H(2,P ∥ nonceLE64), digest = H(3,S). | SHA-256 of the literal ASCII identifier `PulseDAG/PulseHash/round-study/v1/SHAKE256-24`. Selection would require pinning complete specification bytes and regenerating the dependent fixtures. |

The two [matrix](fixtures/pulsehash_v1_1_vectors.json) and [SHAKE](fixtures/pulsehash_round_study_vectors.json) vector files share diagnostic input `pinned-0`. Use the matrix row's chain label and the SHAKE row's `shake24.two_stage` output when checking that pair. For admission tests use full headers under the derived chain ID.

## Decisions that change network identity

Select one proof, a work precision p (0 or 64 fractional bits) and a retarget damping divisor D. The [work profile](fixtures/pulsehash_v1_1_work_profile.txt) credits a non-genesis blue block with floor(2^(256+p)/(T+1)), uses checked 512-bit addition, and requires exact target, ancestry and proof on red blocks. Its retarget expression divides the adjustment by **2**. All four [mixed fixtures](fixtures/pulsehash_v1_1_mixed.json) commit to these profile bytes. D has no separate configuration field.

| Proof | p | Configuration prefix | Effective ID prefix | Genesis prefix |
| --- | ---: | --- | --- | --- |
| Matrix | 0 | 0378d9fc13ec3c05 | 3a4d820886a1ce62 | 2192f21bdb9fe98c |
| SHAKE | 0 | 0378d9fc13ec3c05 | e99561f367dbf07a | 444c30839da2118f |
| Matrix | 64 | d2bd543c118f0be0 | ef7687862533eacf | 2ea61b5948ed14e5 |
| SHAKE | 64 | d2bd543c118f0be0 | 700d73918acc836b | 9f443dff5c6670e5 |

Prefixes identify fixture rows for review. At startup authenticate the whole local profile, including the algorithm digest, config digest, derived effective ID and final genesis hash. The two constructions have identical configuration digests at equal precision. Peer and RPC inputs must never select the verifier. Changing D to 4 or 8 requires committing revised work-rule bytes, deriving fresh identities and regenerating genesis, first-child, fork, transaction and checkpoint vectors. The [pre-genesis recipe](POW_PULSEHASH_IDENTITY_STUDY.md) gives the exact acyclic encoding.

## Difficulty decision for integration

Use **D=8** with matrix v1.1 and Q64 work. The divisor dampens the correction
outside the existing 9,200–10,800 band. The 500 ms cadence target, 20-sample
window, bounds and rounding remain specified by the [D=8 work profile](fixtures/pulsehash_v1_1_work_profile_d8.txt).

In the per-peer simulation at nominal 500 ms delay, D=8 met the recovery
criterion in 12 of 16 trials within 30 seconds. D=4 met it in 6 and D=2 in
0. All four recoveries within 10 seconds used D=4. The median selected-spine
gap was 549.93 ms for D=8 and 526.46 ms for D=4. Prefer the larger 30-second
recovery count in this stress case. These synthetic direct broadcasts leave
multi-hop propagation and real-network cadence to validate before launch.
[PQ-13 data and metric](POW_PULSEHASH_PQ13_STUDY.md)

The [new signed vectors](fixtures/pulsehash_v1_1_mixed_d8.json) use effective ID
`980c653a043b4f8e…` and genesis `50b854e057fdbc06…`. Their mixed and conflicting
histories share this identity. The offline restart verifies both the new
expected target and the independently signed checkpoint. The original D=2
fixtures retain their earlier identity for regression checks.

## Original D=2 offline integration baseline

The first offline wiring baseline used **matrix v1.1 with Q64 work and D=2**.
Q64 preserves distinctions demonstrated by the mixed-target tests. D=2
keeps the existing signed fixtures and identity reproducible during wiring.
The matrix path had the lower CPU verification time in the paired runs.
The baseline is for the offline harness. SHAKE remains a comparison profile.
Measured propagation is required to validate the difficulty on a real network. The D=2 baseline recovered in **0 of 16** of the 500 ms per-peer
trials within 30 seconds.

Use the `control=false`, `precision=64` row of the [mixed fixture](fixtures/pulsehash_v1_1_mixed.json).
The comparator row `control=true` at the same precision has the same config digest
and a distinct algorithm digest, chain ID and genesis. Build the first integration
test around the matrix row, including its 16-block signed prefix and 32-block
terminal tip, order and state pins.

| Consumer | First check |
| --- | --- |
| Node and CPU miner | Derive the same preimage and expected bits from a local template. Submit one fresh solution. Reject an old job after a tip or profile change. |
| Wallet | Authorize and validate the same spend under the pinned chain ID and genesis. Reject a spend from the comparator profile. |
| Recovery | Authenticate startup with the local profile authority before accepting a separately signed checkpoint. Restart from its prefix, replay the suffix and match the pinned tip, order and state. |

The offline replay exercises the last row with separate startup and checkpoint
signers. Node/miner RPC and wallet process wiring remain to be tested.

## Deriving D=8 target bits for a mining job

The opt-in v3 D=8 retarget function consumes a verified newest-first
selected-parent window. The signed DAG replay and the offline RPC router use
the same Rust arithmetic. The router rebuilds the selected-parent window from locally pinned v3 headers
and selection metadata, checks each ancestor proof and checks the genesis if
reached. Only then does it derive the target and check a submitted solution. At a 250 ms observed interval from
`0x207fffff`, the pinned next target is `0x2071c778` for D=8 and
`0x20666665` for D=2. The independent Python retarget and header oracles pin
the D=8 result. Live GHOSTDAG history wiring remains open.

## Daemon profile preflight

The opt-in `pulsehash-study` build exposes an offline command that checks two
local documents and exits before normal daemon startup.

```sh
cargo run --locked -p pulsedagd --features pulsehash-study -- \
  --check-pulsehash-startup local-pin.json signed-profile.json
```

- `local-pin.json` supplies the trusted `chain_id`, `genesis`,
  `algorithm_digest`, `config_digest` and `authority`. The ID and digests are
  hex. The authority is a canonical hybrid public-key envelope. Source this
  file from trusted local configuration.
- `signed-profile.json` supplies a hex `payload` and a canonical hybrid
  `signature` envelope. The payload is the startup domain followed by the
  raw algorithm, config, effective ID and genesis digests.

The checker returns the verified chain and genesis on success. A profile
signed by the pinned key still fails if any bound field differs. Each
document has a 16 KiB read limit. Normal network startup and deployment of
the production authority remain separate.


## Evidence needed for selection and integration

- **Difficulty.** At 500 ms nominal delay with independent per-peer delivery, 0/16, 6/16 and 12/16 seeds met the recovery criterion within 30 seconds for D=2, 4 and 8. Median selected-spine gaps were 493, 526 and 550 ms respectively. Repeat with measured multi-hop propagation and agree the recovery and cadence criteria before selecting D. [Experiment and metric](POW_PULSEHASH_PQ13_STUDY.md)
- **PoW and PQ-13.** Matrix verification was faster in the paired CPU runs. At a shared logical-wire cap, the modeled search iteration with tree comparison took 23,804–24,500 Toffoli layers for the matrix and 332 for SHAKE. The result depends on the circuit schedule. Physical energy, accelerator economics and an independent cryptographic assessment remain open. [PQ-13 evidence](POW_PULSEHASH_PQ13_STUDY.md)
- **Consumer acceptance.** Start node, miner and wallet with one authenticated profile. Mine from a native RPC template and submit through the node. Check stale jobs, wrong bits, foreign genesis and old-work rejection. Replay a mixed-parent DAG through GHOSTDAG, retarget, signed spends, P2P recovery, checkpoint restore and disk reopen. Compare selected tip, blue work, order and state root with independent vectors. [Consumer inventory](POW_PULSEHASH_IDENTITY_STUDY.md) · [Offline signed replay](POW_PULSEHASH_MIXED_REPLAY.md) · [Disk study](POW_PULSEHASH_ROCKSDB_REPLAY.md)

Record the joint recommendation and owner's chosen profile before freezing network parameters. Retire KHeavyHash, including legacy miner paths, after replacement validation under the [migration plan](NATIVE_POW_REPLACEMENT_PLAN.md).

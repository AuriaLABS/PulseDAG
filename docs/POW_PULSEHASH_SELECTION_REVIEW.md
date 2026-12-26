# PulseHash candidate selection review

## Activation decision

**The protocol owner approved activation of PulseHash matrix v1.1 with Q64 work and D=8 retarget damping on 19 December 2026.** This follows the 16 December selection and supersedes earlier statements limiting that selection to implementation. This approval applies to the single canonical native v3 proof. Activation is approved; production runtime integration and exact-candidate evidence remain pending.

| Scope | Status |
| --- | --- |
| Approved profile | Use the [matrix specification](fixtures/pulsehash_v1_1_study_spec.txt) and [D=8 integer rules](fixtures/pulsehash_v1_1_work_profile_d8.txt) pinned in the [integration decision](NATIVE_V3_DECISIONS_20261218.md#pow-01-inventory-and-delivery-estimate). The work precision is 64. The zero-precision control and alternative study proofs are excluded. |
| Runtime | The node must authenticate the network identity and genesis locally. Migrate the nine native verifier calls, connect the serialized GD-08 writer and live miner/RPC, and retire legacy CPU and GPU paths. Verify replay and recovery on the exact candidate. Keep startup closed on missing or inconsistent identity. |
| Public operation | The four offline study identities remain reserved. Production K, network parameters and genesis are still open. [#781](https://github.com/AuriaLABS/PulseDAG/issues/781) retains separate launch decisions. Testnet and mainnet remain **NO-GO**, monetary mining **OFF** and contracts **INACTIVE**. |

Record runtime activation separately in [#1628](https://github.com/AuriaLABS/PulseDAG/issues/1628) with the effective chain ID, genesis, source and binary identities, and evidence of the proof accepted by the node. An approval entry alone cannot establish that a node has switched engines.

## Selection and implementation history

On 2026-12-16 the owner
approved matrix v1.1 with Q64 work and D=8 for canonical replacement. The offline integration was consolidated by
[#1745](https://github.com/AuriaLABS/PulseDAG/pull/1745). Snapshot and
serialized-writer regressions through [#1750](https://github.com/AuriaLABS/PulseDAG/pull/1750)
are integrated. The accepted-state handoff baseline is
`5c5b02bdc184aed773ca02d3d004ac03bb59baae`; the latest verifier integration is recorded below at `529873b66d8ceba85a91eb96ff2f8f5e1dfebd8d`. The owner selection and outstanding technical review are tracked in [#1628](https://github.com/AuriaLABS/PulseDAG/issues/1628).
Public testnet and mainnet remain **NO-GO** under
[#781](https://github.com/AuriaLABS/PulseDAG/issues/781).

## Rules reproduced in the offline implementations

Both studies serialize the bounded v3 header under the effective chain ID. Omit the nonce field entirely from the proof preimage. Supply the nonce as eight little-endian bytes at the second hash stage. Compare the unsigned 32-byte big-endian digest to the target, accepting equality. Independently derive the exact canonical expected bits from validated ancestry. The block ID is SHA-256 of the full canonical header, including the nonce.

| Proof under review | Reproducible definition | What the existing algorithm identifier commits to |
| --- | --- | --- |
| Matrix v1.1 | Domain-separated TurboSHAKE256, a public 64 × 64 matrix derived from the effective ID, up to 16 draws, exact integer mixing, 32-byte final digest. | SHA-256 of the complete [ASCII study profile](fixtures/pulsehash_v1_1_study_spec.txt), with CRLF normalized to LF and the final LF included. |
| Matrix-free SHAKE256-24 | Let H(t,m) be 32 bytes of SHAKE256 over ASCII `PulseDAG/PulseHash/round-study/v1`, one tag byte t, then m. Compute P = H(1,preimage), S = H(2,P ∥ nonceLE64), digest = H(3,S). | SHA-256 of the literal ASCII identifier `PulseDAG/PulseHash/round-study/v1/SHAKE256-24`. Selection would require pinning complete specification bytes and regenerating the dependent fixtures. |

The two [matrix](fixtures/pulsehash_v1_1_vectors.json) and [SHAKE](fixtures/pulsehash_round_study_vectors.json) vector files share diagnostic input `pinned-0`. Use the matrix row's chain label and the SHAKE row's `shake24.two_stage` output when checking that pair. For admission tests use full headers under the derived chain ID.

## Decisions that change network identity

Select one proof, a work precision p (0 or 64 fractional bits) and a retarget damping divisor D. The [work profile](fixtures/pulsehash_v1_1_work_profile.txt) credits a non-genesis blue block with floor(2^(256+p)/(T+1)), uses checked 512-bit addition, and requires exact target, ancestry and proof on red blocks. Its retarget expression divides the adjustment by **2**. All four historical [D=2 mixed fixtures](fixtures/pulsehash_v1_1_mixed.json) commit to those bytes. The D=8 profile below has revised work-rule bytes. D has no separate configuration field.

| Proof | p | Configuration prefix | Effective ID prefix | Genesis prefix |
| --- | ---: | --- | --- | --- |
| Matrix | 0 | 0378d9fc13ec3c05 | 3a4d820886a1ce62 | 2192f21bdb9fe98c |
| SHAKE | 0 | 0378d9fc13ec3c05 | e99561f367dbf07a | 444c30839da2118f |
| Matrix | 64 | d2bd543c118f0be0 | ef7687862533eacf | 2ea61b5948ed14e5 |
| SHAKE | 64 | d2bd543c118f0be0 | 700d73918acc836b | 9f443dff5c6670e5 |

Prefixes identify fixture rows for review. At startup authenticate the whole local profile, including the algorithm digest, config digest, derived effective ID and final genesis hash. The two constructions have identical configuration digests at equal precision. Peer and RPC inputs must never select the verifier. A divisor change commits revised work-rule bytes and requires regenerated identity, genesis, first-child, fork, transaction and checkpoint vectors. The [pre-genesis recipe](POW_PULSEHASH_IDENTITY_STUDY.md) gives the exact acyclic encoding.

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

Both [D=8 signed histories](fixtures/pulsehash_v1_1_mixed_d8.json) use these
study identity values. The binary configuration and header framing can be
reproduced with the [independent replay oracle](../scripts/pulsehash_mixed_study.py).

| Field | Study value |
| --- | --- |
| Proof specification SHA-256 | `70347c83b67766b02625b5d289c86b4b654600e40d6f2d925cc3f94eab150783` |
| D=8 work rules SHA-256 | `aefa0aba21c331ddaa00269f771c4de68d7a646a5543f069f641a5785101eab6` |
| Configuration digest | `2642c0358484762aff0b82d5f45e80cfa819490d8cd0e8b7ed49be1ecf254b90` |
| Effective chain ID | `980c653a043b4f8ec541186165977652fe583bdf786877adaa7b0c03c99f465e` |
| Genesis hash | `50b854e057fdbc062e0a062fcc8ecdb24c9ee9b2a3a223053ba4e400b6a0bbd1` |
| Trial GHOSTDAG K | 3 |
| Target cadence and retarget window | 500 ms and up to 20 selected ancestors |
| Initial target and next target at a 250 ms observed interval | `0x207fffff` and `0x2071c778` |

The offline restart verifies the D=8 target and independently signed
checkpoint. The fixture identity is for the offline study.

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

The offline replay uses separate startup and checkpoint signers. The D=8 tests also exercise the wallet wire format, startup binding and RPC-to-CPU-miner round trip.

## Deriving D=8 target bits for a mining job

The opt-in v3 D=8 retarget function consumes a verified newest-first
selected-parent window. The signed DAG replay and the offline RPC router use
the same Rust arithmetic. The router rebuilds the selected-parent window from locally pinned v3 headers
and selection metadata, checks each ancestor proof and checks the genesis if
reached. Only then does it derive the target and check a submitted solution. At a 250 ms observed interval from
`0x207fffff`, the pinned next target is `0x2071c778` for D=8 and
`0x20666665` for D=2. The independent Python retarget and header oracles pin
the D=8 result. The offline router derives the multiparent selection with the GHOSTDAG study scorer. Live history must come from the accepted consensus journal.

## Daemon profile preflight

The opt-in `pulsehash-study` build exposes an offline command that checks two
local documents and exits before normal daemon startup.

```sh
cargo run --locked -p pulsedagd --features pulsehash-study -- \
  --check-pulsehash-startup local-pin.json signed-profile.json
```

- `local-pin.json` supplies the trusted `chain_id`, `genesis`,
  `algorithm_digest`, `work_rule_digest`, `config_digest`,
  `genesis_timestamp_ns` and `authority`. The ID and digests are hex; the
  timestamp is a nonzero integer in nanoseconds. The authority is a canonical
  hybrid public-key envelope. Source this file from trusted local configuration.
  The selected matrix and D=8 digest must equal the approved byte commitments;
  the genesis is independently reconstructed using the canonical unmined
  zero-issuance constructor and must match the pinned hash.
- `signed-profile.json` supplies a hex `payload` and a canonical hybrid
  `signature` envelope. The payload is the literal ASCII domain
  `PulseDAG/PulseHash/startup-pin-d8-study/v1` followed by the five raw 32-byte
  fields (algorithm, D=8 work rules, config, effective ID, genesis) and the
  eight-byte little-endian genesis timestamp. Both signatures must be valid.
  The generic startup-pin-study/v1 comparison signature is rejected; regenerate
  offline fixture signatures. This is a signed-message separation, not a second
  protocol version.

The checker returns the verified chain and genesis on success. A profile
signed by the pinned key still fails if any bound field differs. Each
document has a 16 KiB read limit. Normal network startup and deployment of
the production authority remain separate. The config digest and effective ID
are still independently supplied local study values; this check does not
freeze a canonical public manifest or derive its final chain ID.


## Reproducing the multiparent restart

```sh
python3 scripts/pulsehash_mixed_study.py
cargo test --locked -p pulsedag-rpc --features pulsehash-study --test pulsehash_d8_rpc_study
cargo test --locked -p pulsedagd --features pulsehash-study --test pulsehash_startup_check \
  -- --ignored --skip pulsehash_rocksdb_fixture_exchange --test-threads=1
```

The daemon test reopens RocksDB, derives the fixture template, checks the
pinned solution, and rejects the old generation after the merge is stored.
The history commitment uses SHA3-256 over the versioned domain, chain ID,
genesis, generation, tip and sorted header IDs. Reordering the same set
preserves the commitment. A replacement header at the same tip and
generation is rejected. The offline template command gets the expected
commitment from its local caller. The HTTP test mines and replays the
fixture. [x86-64 and ARM64 evidence](https://github.com/AuriaLABS/PulseDAG/actions/runs/49608099246)

## Decisions and integration handoff

| Open item | Evidence required to close it |
| --- | --- |
| Technical review | The owner approved activation on 2026-12-19. Complete the internal cross-review and disclose uncertainties about energy use and specialized hardware. |
| Difficulty and PQ-13 | Carry forward D=8 for integration. Review measured propagation against the simulated cadence and recovery criteria. Record the assumptions about concentration, quantum search and retarget under the selected proof. |
| Authenticated startup | Define who provides the trusted local manifest and key material. Bind the approved chain, genesis, algorithm and configuration across daemon, miner and wallet. Test profile replacement and foreign ancestry. |
| Accepted GD-08 journal | Commit the accepted generation, selected tip, validated header set commitment and monetary state together. Read a coherent snapshot for a mining job and recheck its generation at submission. Test restart, branch switch, stale job and invalid ancestry against the authoritative writer. |
| Single live PoW | Move validator, miner, RPC, retarget, storage, P2P and checkpoint consumers to the approved proof. Validate signed replay and recovery, then remove the active KHeavyHash paths and fallback under the migration plan. |

See the [PQ-13 study](POW_PULSEHASH_PQ13_STUDY.md), [consumer inventory](POW_PULSEHASH_IDENTITY_STUDY.md),
[migration plan](NATIVE_POW_REPLACEMENT_PLAN.md) and
[GD-08 authority](https://github.com/AuriaLABS/PulseDAG/issues/1466).

## Accepted-state boundary: implementation contract

This is the next implementation contract, not an implemented production API.
The following boundaries are separate at the source baseline above:

| Existing component | Verified scope | Missing production guarantee |
| --- | --- | --- |
| `crates/pulsedag-storage/src/pulsehash_history_disk.rs` | One bounded offline record contains generation, tip and at most 32 headers. | It does not record accepted transactions, UTXOs, supply or consensus authority. |
| `crates/pulsedag-rpc/src/pulsehash_d8_study.rs` | Pinned history binds a retained job to generation and the complete header commitment; submission checks proof and job fields. | The caller must supply current history and serialize admission. The method neither refreshes storage nor commits a block. |
| `crates/pulsedag-storage/src/native_accepted_disk_v3.rs` | Read-only native snapshots; test-only serialized linear writer rejects competing writes and disables itself after uncertain errors or panics. | Its existing native proof verifier and linear monetary fixtures are not PulseHash production acceptance or complete hybrid multiparent evaluation. |

Do not connect these components by treating a valid share, a header history
commitment, or matching database namespaces as economic acceptance.

The production implementation must provide one private, validated transition
type. Only the canonical consensus evaluator may construct it. Bind the
approved algorithm/configuration/chain/genesis, the exact previous accepted
generation and history commitment, candidate block ID, selected tip, derived
GD-08 order, UTXO changes, monetary state and supply. No RPC payload may supply
a trusted transition or choose a verifier.

The writer must own the serialization boundary. Expensive bounded evaluation
may run outside its lock against an immutable snapshot, but inside the lock
it must recheck the transition's complete base identity, generation and
history commitment against current accepted state. A mismatch rejects the
transition or requires a fresh evaluation; never relabel an old transition
with the latest generation. Verify the retained job against that same state.
All other accepted-state mutations must use this boundary too.

Commit body, membership, consensus journal, selected tip, generation,
validated history commitment and monetary changes in one synchronous atomic
batch. Publish in-memory accepted state and notify miners only after successful
persistence. On an uncertain storage result or unwinding, disable writes until
reopening and auditing durable state. An error is not proof of rollback.
A process-kill/power-loss test remains distinct from the existing unwind test.

Acceptance evidence for that implementation remains open:

- Race two valid transitions from one base: exactly one commits; the loser
  cannot call persistence or publish a new in-memory tip.
- Reject stale jobs after generation, branch or history changes, including
  unchanged selected tips. Reject foreign identity and substituted ancestry.
- Reject invalid spends, conflicting multiparent transactions and incorrect
  monetary roots before any write; preserve writer usability after rejection.
- Inject failure before the batch, after sync and before memory publication;
  restart and compare durable state with independent full monetary replay.
- Exercise actual process termination, incomplete namespaces and recovery;
  never infer crash durability from caught Rust panics.
- Reproduce the approved-proof signed multiparent corpus on x86-64/ARM64 and
  required release platforms. Historical native-work fixtures are not evidence
  for the replacement proof.

## Integrated safety evidence

[#1750](https://github.com/AuriaLABS/PulseDAG/pull/1750) passed 25/25 candidate
workflows at `d219e53e903571f7964145f6951a47a412513039`, with
[Codex code review reporting no findings](https://github.com/AuriaLABS/PulseDAG/pull/1750#issuecomment-7779585013).
The [writer safety steps](https://github.com/AuriaLABS/PulseDAG/actions/runs/49858658849)
passed on x86-64 and ARM64. Its merge
`53df52e0acb737247837eba8260476d8bd75e39e` has the same tree
`4c7254a7e5961ce0949afeab139e54119d44c8f2`; all 13 observed push workflows
at that merge subsequently passed. These counts apply to those exact commits,
not later main commits. Code review is not an independent cryptographic audit.

The [activation decision](#activation-decision) covers the selected proof.
Complete the accepted transition above and the outstanding technical review.
Additional test-only writer regressions alone cannot close #1466 or authorize
live mining.

The selected proof specification digest is `70347c83b67766b02625b5d289c86b4b654600e40d6f2d925cc3f94eab150783`; the selected D=8 work-rule digest is `aefa0aba21c331ddaa00269f771c4de68d7a646a5543f069f641a5785101eab6`. The fixture chain/configuration/genesis remain study values, not an approved production network manifest. This owner decision does not certify joint review, energy efficiency, ASIC resistance or quantum resistance.


## Explicit selected-proof header verifier — 2026-12-17

[#1752](https://github.com/AuriaLABS/PulseDAG/pull/1752) merged at
`529873b66d8ceba85a91eb96ff2f8f5e1dfebd8d`. The existing PulseHash CPU profile now exposes explicit `evaluate_header` and `verify_header` methods sharing the CPU-job digest path. The verifier requires locally derived expected compact bits and makes no legacy fallback attempt. Regression tests cover independently pinned header digests, miner/verifier agreement, malformed or wrong-target headers and old-valid/PulseHash-invalid proof.

All 44 observed PR workflows passed at `7279c0b88a98d59d36814eeec6574287b1d70dfb`, including [x86-64/ARM64 verifier, wallet, daemon, RPC–miner and RocksDB restart](https://github.com/AuriaLABS/PulseDAG/actions/runs/49920973012). Codex reported no findings at the preceding functional head; the final delta was verified to be rustfmt-only. All 32 post-merge workflows subsequently passed (see #1466); these counts are not launch evidence.

The API remains under the existing test/pulsehash-study gate. Legacy canonical callers remain unswitched. The bounded storage-frame decoder and offline replay steps below are integrated; next connect the authenticated production profile and verified frames to complete GD-08 monetary evaluation, then serialize current-job validation, atomic commit and publication as specified above. A verified header alone cannot establish valid transactions, supply, monetary state or accepted membership. Live RPC admission and public launch remain pending.

## Hybrid frame decoding and signed recovery evidence — 2026-12-18

The following merged results extend the selected-proof offline evidence baseline through `c32f6e1f39f71dd0103e1eb7cce3d75e22428ec4`. The production admission contract above remains open.

| Integrated change | Exact evidence and scope | Not established |
| --- | --- | --- |
| [#1759](https://github.com/AuriaLABS/PulseDAG/pull/1759), merge `1f148ea5900abf6510def362c6c535ee609d4d8e` | Gated `PulseHashHybridEnvelopeFrame` decoder checks bounded strict framing, trusted caller binding, witness commitment, amountless reward claim, expected compact bits, proof and hybrid spend authorization. [32 PR workflows, 44 checks](https://github.com/AuriaLABS/PulseDAG/actions/runs/50159856640), 17 post-merge workflows passed. | Authenticated production manifest, UTXO ownership, reward/issuance, accepted membership or live writer. |
| [#1764](https://github.com/AuriaLABS/PulseDAG/pull/1764), merge `eb5c692d878390ab14658f3a823639b8ace0f6b5` | Two pinned matrix Q64 D=8 study histories; total 32 suffix frames across slots 17–32, signed spends at 17 and 32. After sync commit, process exit and read-only reopen, verified profile, target, parent chain and byte-exact envelopes before replay. [Both architectures](https://github.com/AuriaLABS/PulseDAG/actions/runs/50161587784) matched 55 result lines; 6/6 PR and 12/12 post-merge workflows. | Production process-kill/power-loss durability, trusted accepted checkpoint, supply or reward settlement. |
| [#1766](https://github.com/AuriaLABS/PulseDAG/pull/1766), merge `bc68c86e4379298c578da2c95f5ad1d3430a162b` | Independent #1699 Python ordinary-spend accounting compares the exact restored envelopes, GD-08 order/roles, accepted/skipped sets, reasons, fees, balances and final rows/roots. Both study policies leave 99/97 of 100 synthetic units at slots 16/32; the red-dependent exclusion reason differs. [x86-64/ARM64](https://github.com/AuriaLABS/PulseDAG/actions/runs/50173481442) agree across 60 result lines and reject fee, root, order and role mutations; 5/5 PR and 5/5 post-merge workflows. | Choice of red policy, production issuance, rewards/maturity, complete monetary evaluator or accepted-state authority. |
| [#1769](https://github.com/AuriaLABS/PulseDAG/pull/1769), merge `91b7e930379c0938a201b0baa29873caedb4e0e9` | All 37 PR workflows, 63 checks and 23 post-merge workflows passed. [x86-64](https://github.com/AuriaLABS/PulseDAG/actions/runs/50238365886/job/154944718338) and [ARM64](https://github.com/AuriaLABS/PulseDAG/actions/runs/50238365886/job/154944718871) produced four byte-identical Rust/Python reports covering two signed D=8 histories at positions 16 and 32. The 100-atom opening becomes 99 spendable plus 1 fee, then 97 plus 3. | A funded test opening cannot establish issuance from genesis, maturity or finality. |
| [#1770](https://github.com/AuriaLABS/PulseDAG/pull/1770), merge `c32f6e1f39f71dd0103e1eb7cce3d75e22428ec4` | All 39 PR workflows and 65 checks passed. [x86-64](https://github.com/AuriaLABS/PulseDAG/actions/runs/50247259875/job/154973779279) and [ARM64](https://github.com/AuriaLABS/PulseDAG/actions/runs/50247259875/job/154973779690) matched 192 claim positions and eight reserve summaries. A separate zero-opening replay checks all branch roots before maturity. | The 32-block study covers up to 16 economic seconds. It cannot establish settlement after 3,600 seconds, finality or live monetary acceptance. |

For the signed histories at position 32, the all-position clock schedules 11,721,500,713 atoms. Counting only selected and blue positions schedules 10,988,906,919. In each case 3 fee atoms move into the reserve without increasing issuance. Those are historical comparison hypotheses. The owner has since approved the selected/blue-only rule in [#1810](https://github.com/AuriaLABS/PulseDAG/pull/1810); production enforcement remains open in [#1410](https://github.com/AuriaLABS/PulseDAG/issues/1410) and #1466.

To reproduce the offline frame and recovery checks, run these commands.

```sh
cargo test --locked -p pulsedag-storage --features pulsehash-study --lib pulsehash_frame_
python3 scripts/test_pulsehash_rocksdb.py
```

The caller still supplies a profile, chain/genesis binding, expected target and budget. A valid frame is not a trusted monetary transition. The [#1702 corpus](https://github.com/AuriaLABS/PulseDAG/issues/1702) merged in [#1765](https://github.com/AuriaLABS/PulseDAG/pull/1765) at `9a3b2b870c71871a7ce056d329300050da5cad49`. Its K=1 study uses historical KHeavyHash and demonstrates fee sensitivity to red eligibility. Keep it separate from D=8 evidence. The remaining P0/T0 work is authenticated production identity, complete approved-proof multiparent economic evaluation (including ownership, issuance, reward maturity and roots), serialized atomic accepted-state publication, live RPC/miner admission and legacy removal. No GO.

## Offline reference independence — 2026-12-18

[#1772](https://github.com/AuriaLABS/PulseDAG/pull/1772) merged at `b54c3f6aa14ce1fbfc92a5596e2e139bab09482e` (14/14 PR and 7/7 push workflows passed). Offline PulseHash identity, fork, mixed-study and vector-generator Python modules now share the neutral native-v3 SHA header serializer. The [isolated regeneration gate](https://github.com/AuriaLABS/PulseDAG/blob/b54c3f6aa14ce1fbfc92a5596e2e139bab09482e/.github/workflows/pow-pulsehash-candidate.yml) reproduces the pinned consensus and compact-target fixtures byte for byte without the KHeavyHash oracle. The separate historical negative control still recomputes KHeavyHash and checks the target distinction. This retires an offline dependency only; no active Rust proof, GPU kernel or mining API path is switched.

[ARM64 isolated regeneration](https://github.com/AuriaLABS/PulseDAG/actions/runs/50248873838/job/154979089972), [neutral header vectors](https://github.com/AuriaLABS/PulseDAG/actions/runs/50248873873/job/154979089711) and [historical negative control](https://github.com/AuriaLABS/PulseDAG/actions/runs/50248873858/job/154979089403) passed at `6fb73e8e68b10168460e5de793323ef362667534`. No golden fixture changed. Continue to require separate exact-candidate consensus integration, GPU parity or retirement, authenticated identity and the accepted-state boundary; these results are not cryptanalytic or production mining evidence.

## First maturity and isolated durable receipts — 2026-12-18

| Integrated change | Exact candidate evidence | Remaining limits |
| --- | --- | --- |
| [#1771](https://github.com/AuriaLABS/PulseDAG/pull/1771), merge `21ce547056271c1b142d2684a78d66a5cc234f93` | 9/9 PR workflows; [x86-64/ARM64](https://github.com/AuriaLABS/PulseDAG/actions/runs/50249887540) competing solutions, explicit exits before sync and after sync before publication, exact keyspace replay. | Claim-only isolated keys; no interruption within the write or physical power loss. |
| [#1775](https://github.com/AuriaLABS/PulseDAG/pull/1775), merge `367f58900817f9560364b0869adaa049dc5e6368` | 8/8 PR workflows; [two architectures](https://github.com/AuriaLABS/PulseDAG/actions/runs/50259020696) separate loopback miner and test daemon, one HTTP 201 and one 409, duplicate/stale rejection, winning receipt matches reopened tip. | Two fixture bodies only, before maturity, no public route or general acceptance. |
| [#1777](https://github.com/AuriaLABS/PulseDAG/pull/1777), merge `f24655e2c38bf86d062d421c32079990f76143b1` | 37/37 PR workflows after one P2P saturation rerun; [two architectures](https://github.com/AuriaLABS/PulseDAG/actions/runs/50261127616) reproduce zero-issuance fork to positions 7,201/7,202, first two maturities and signed spend; premature spending, invalid root and both signature-component mutations rejected. | Fixed fork, one spend per child, in-memory trial; historical red-policy comparison; this specific fixture does not establish finality, mature reorg or durable signed reward spend. |

The first P2P saturation attempt on #1777 timed out (4/5); the same-SHA retry passed 5/5. [#1830](https://github.com/AuriaLABS/PulseDAG/pull/1830) subsequently integrated bounded resubmission and dependency-source recovery (25/25 PR workflows); [#1782](https://github.com/AuriaLABS/PulseDAG/pull/1782) integrated the evidence collector on 23 December (9/9 PR workflows at `151e03158dd916c026c48e4a310be761fbccd2cd`, including all five repetitions). The merge `d309cdc7246d2dc04fc814ca7bec51d4de6d3790` has separate push validation; #1684 remains open and the earlier intermittent delivery failure is not considered resolved. The [reproduction guide](POW_PULSEHASH_ROCKSDB_REPLAY.md) separates the three scopes. Do not equate independent evidence for bounded maturity and bounded pre-maturity persistence with end-to-end production monetary authority.

## Subsequent isolated integration — 2026-12-20

The [GD-08 decision #1810](https://github.com/AuriaLABS/PulseDAG/pull/1810) approves selected/blue-only economic time and settlement (red bodies still require full validation). [#1792](https://github.com/AuriaLABS/PulseDAG/pull/1792) verifies a separate K=32 zero-issuance maturity/spend and RocksDB reopen study (45/45 PR workflows). [#1798](https://github.com/AuriaLABS/PulseDAG/pull/1798) issues two jobs from audited study state and the actual winning nonce in both K=3 and K=32 loopback profiles (46/46 PR workflows). [#1826](https://github.com/AuriaLABS/PulseDAG/pull/1826) binds the isolated maturity writer's validated transitions to the audited accepted base (24/24 PR workflows). None establishes the production monetary writer, general multiparent admission, actual power-loss durability or public mining.

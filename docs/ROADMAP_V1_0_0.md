# ROADMAP v1.0.0 — Pulse Layer Differentiation

Status: **ACTIVE PULSEDAG 1.0.0 CANDIDATE ROADMAP**

Original date: 2026-09-15 UTC  
Last status reconciliation: 2026-12-19 (Europe/Madrid)

This document is the active product/protocol roadmap for the `v1.0.0` candidate line.

The v1.0.0 repository/version bump and native-v3 CI target are authorized for development. They do **not** authorize a tag, GitHub Release, public-testnet launch, mainnet launch, default high-cadence activation, PulseVM activation, or `contracts_enabled=true`.

PulseDAG 1.0.0 is the software release line. Native-v3 is the sole supported network protocol (initial and only). PulseDAG has never deployed a public network. There are no predecessor network releases, historical balances or compatibility/migration obligations. The first network is native-v3 public testnet. Applicable prototype regressions remain useful but do not establish native acceptance. All launch evidence must be bound to the exact candidate SHA.

Physical NVIDIA/AMD acceptance is not a v1.0.0 GO prerequisite under #781/#794; production GPU claims remain separately gated.

## First-network post-quantum milestone — 2026-12-03

First-network PQC ([#1601](https://github.com/AuriaLABS/PulseDAG/issues/1601), PQ-01–PQ-14): mandatory Ed25519 AND ML-DSA-65 authorization from genesis, canonical binary encoding, wallet and coinbase `pulseq1`, native monetary replay, independently pinned hybrid checkpoints, bounded resource policy and local/CI five-daemon recovery with >=32 blocks and real hybrid transfers. PQ-01–08, PQ-10–11 are T0 blockers; PQ-09 (hybrid P2P), PQ-12 (internal PQC technical/security review; external human audit optional per owner decision 2026-12-11), PQ-13 (quantum mining risk assessment), PQ-14 (release signatures) are pre-mainnet work. No historical migration or classical-only fallback. All checks require exact-candidate evidence. This milestone does not authorize public-network launch or activation of any feature beyond its separately approved scope.

See [PQC implementation plan](POST_QUANTUM_CRYPTOGRAPHY.md).

## Mandatory independent native PoW — owner decision 2026-12-05

[POW-01 / #1628](https://github.com/AuriaLABS/PulseDAG/issues/1628) is a new P0/T0 public-testnet prerequisite. PulseDAG will replace KHeavyHash before genesis, with no public compatibility, fallback or dual-algorithm admission. The owner selected **PulseHash matrix v1.1, Q64 work and D=8 retarget damping** on 2026-12-16. The owner [approved activation](POW_PULSEHASH_SELECTION_REVIEW.md#activation-decision) on 2026-12-19. Activation is approved by the owner. Implementation review, the runtime switch and exact-candidate evidence remain open. Claude leads the existing candidate design/reference work; ChatGPT scope is dependency inventory, independent review/vectors, native consensus/mining integration and CI. Coordinate one shared versioned specification; do not overwrite or duplicate the existing candidate.

| Proposed checkpoint | POW-01 deliverable |
| --- | --- |
| 2026-12-18 | [Full-tree inventory and migration estimate](NATIVE_V3_DECISIONS_20261218.md) recorded. PulseHash selected. Nine direct native verifier calls, live wiring and residual security/economic review remain open. |
| 2026-12-19 | **PulseHash activation approved by the owner.** Bind the exact profile to an authenticated identity, complete the single-proof migration and verify durable monetary acceptance before switching the runtime. Public GO remains separate. |
| 2027-01-15 | Complete reference/vector evidence and measured CPU baseline review for the selected profile. |
| 2027-02-12 | Native CPU miner/validator, GHOSTDAG work/retarget, RPC, genesis and persistence identity integration. |
| 2027-02-26 | Regenerated exact new-PoW fixtures, security/fuzz evidence and offline native recovery/replay. |
| 2027-03-12 | Integrated candidate freeze if all T0 evidence permits. |
| 2027-03-26 | Independent readiness review. |
| 2027-03-31 | Conditional public testnet target, at risk pending measured PoW integration re-estimate. |

Existing mandatory hybrid authorization and monetary/persistence work continue. Necessary P2P/security and fuzz work continues in parallel (#1621–#1624); discretionary refactoring and CI consolidation yield capacity to POW-01 under the 2026-12-13 priority override. Physical GPU acceptance remains separately gated; replace or retire old GPU kernels without claiming support. No unreviewed novel cryptographic primitive or unsupported ASIC/quantum-resistance claim. See [POW replacement plan](NATIVE_POW_REPLACEMENT_PLAN.md). Public launch remains subject to [#781](https://github.com/AuriaLABS/PulseDAG/issues/781). Monetary mining remains off.

## Current engineering evidence — 2026-12-18

Technical evidence baseline: `main@47b741847fe599fcd7868693120ad0bfabb2509d` (integration inventory updated 2026-12-20); workflow counts below apply to the individual cited candidates, not a fully validated release head. Integrated means merged within the stated scope; test/experimental evidence does not establish native public monetary admission.

| Front | Verified status and scope | Remaining acceptance |
| --- | --- | --- |
| POW-01 / #1628 | Owner-selected matrix v1.1 / Q64 / D=8; offline study consolidated in [#1745](https://github.com/AuriaLABS/PulseDAG/pull/1745). [#1752](https://github.com/AuriaLABS/PulseDAG/pull/1752) integrates explicit opt-in header evaluation/verification, shared CPU-job digest, expected-bits and cross-algorithm rejection; [#1759](https://github.com/AuriaLABS/PulseDAG/pull/1759) adds bounded hybrid-frame verification and [#1764](https://github.com/AuriaLABS/PulseDAG/pull/1764) verifies two signed D=8 histories after offline RocksDB restart. | Bind production identity, switch canonical validator/miner, accepted storage, RPC/P2P and remaining fixtures to one authenticated proof; retire legacy active paths; finish internal review. |
| GD-08 / #1466 | [#1748](https://github.com/AuriaLABS/PulseDAG/pull/1748) pins study jobs and native reads to generation/history; [#1749](https://github.com/AuriaLABS/PulseDAG/pull/1749) and [#1750](https://github.com/AuriaLABS/PulseDAG/pull/1750) integrate test-only writer serialization, errors and unwind recovery; [#1766](https://github.com/AuriaLABS/PulseDAG/pull/1766) independently cross-checks restored ordinary-spend conflict, fee, balance and root results. [#1765](https://github.com/AuriaLABS/PulseDAG/pull/1765) integrated the historical proof corpus. [#1769](https://github.com/AuriaLABS/PulseDAG/pull/1769) matched four D=8 Rust/Python replay reports on x86-64 and ARM64. | Implement the approved selected/blue-only rules in the hybrid multiparent evaluator and atomic writer. Verify stale jobs, crash recovery and publication after persistence. |
| P2P / #1684 | [#1754](https://github.com/AuriaLABS/PulseDAG/pull/1754) adds repeated real-daemon controlled-saturation CI; [#1756](https://github.com/AuriaLABS/PulseDAG/pull/1756) corrects the negative control's flood timing. | Verify updated exact-head artifacts, remaining convergence/lifecycle findings and native monetary response/admission binding; tracker remains open. |
| Hybrid PQC / #1601 | [#1746](https://github.com/AuriaLABS/PulseDAG/pull/1746) integrates fips204 0.5.1 security update. Hybrid authorization remains mandatory from genesis. | Full approved-proof economic admission, final exact-candidate review and PQ-specific acceptance; no quantum/ASIC-resistance or energy-efficiency claim. |
| Identity and operations / #1049 #781 | Study identity and offline startup binding only; no authorized public monetary network. | Freeze testnet-only genesis/config/signing/storage identity, reviewed activation boundary, clean release, operator/incident/reset controls and exact-candidate GO. |

[#1752 candidate CI](https://github.com/AuriaLABS/PulseDAG/actions/runs/49920973012): 44/44 observed pull-request workflows at `7279c0b88a98d59d36814eeec6574287b1d70dfb`, including both CPU architectures and RocksDB. All 32 post-merge workflows passed. The subsequent #1759/#1764/#1766 PR workflows passed 32/32, 6/6 and 5/5 respectively; their offline results do not prove monetary admission. The next critical implementation is approved-proof GD-08 evaluation and the [serialized accepted-state boundary](POW_PULSEHASH_SELECTION_REVIEW.md#accepted-state-boundary-implementation-contract).

The active conditional delivery target remains **2027-03-31** (April contingency); [#1468](https://github.com/AuriaLABS/PulseDAG/issues/1468) tracks execution, and [#781](https://github.com/AuriaLABS/PulseDAG/issues/781) remains the sole GO record. **TESTNET NO-GO / MAINNET NO-GO / monetary mining OFF / contracts INACTIVE.**

**Integrated experiment on 18 December.** [#1770](https://github.com/AuriaLABS/PulseDAG/pull/1770) merged after 39/39 PR workflows. The bounded replay compares two pre-maturity reward schedules. At position 32 the signed study histories differ by 732,593,794 issued atoms between policies despite matching spendable balances. [#1410](https://github.com/AuriaLABS/PulseDAG/issues/1410) records the owner's choice for integration. Only selected and blue positions earn rewards and advance the 7,200-interval maturity clock.

**Integrated offline validation.** [#1771](https://github.com/AuriaLABS/PulseDAG/pull/1771) (9/9 PR workflows) covers the two-solution race and exits before and after synchronous persistence; [#1775](https://github.com/AuriaLABS/PulseDAG/pull/1775) (8/8) connects separate loopback fixture processes and verifies the winning receipt against the reopened RocksDB tip. [#1777](https://github.com/AuriaLABS/PulseDAG/pull/1777) (37/37 after a P2P rerun) covers the first two maturities and a signed spend in memory from zero issuance. [#1772](https://github.com/AuriaLABS/PulseDAG/pull/1772) (14/14 PR, 7/7 push) removes the offline oracle dependency, not the [active mining paths](NATIVE_POW_REPLACEMENT_PLAN.md#where-the-mining-protocol-still-uses-kheavyhash).

The [GD-08 decision #1810](https://github.com/AuriaLABS/PulseDAG/pull/1810) approves selected/blue-only economic time and settlement (red bodies still require full validation). [#1792](https://github.com/AuriaLABS/PulseDAG/pull/1792) verifies a separate K=32 zero-issuance maturity/spend and RocksDB reopen study (45/45 PR workflows). [#1798](https://github.com/AuriaLABS/PulseDAG/pull/1798) issues two jobs from audited study state and the actual winning nonce in both K=3 and K=32 loopback profiles (46/46 PR workflows). [#1826](https://github.com/AuriaLABS/PulseDAG/pull/1826) binds the isolated maturity writer's validated transitions to the audited accepted base (24/24 PR workflows). None establishes the production monetary writer, general multiparent admission, actual power-loss durability or public mining.

[#1830](https://github.com/AuriaLABS/PulseDAG/pull/1830) integrated bounded P2P recovery after saturation (25/25 PR workflows; push validation remains separate); [#1782](https://github.com/AuriaLABS/PulseDAG/pull/1782) integrated the evidence collector on 23 December (9/9 PR workflows at `151e03158dd916c026c48e4a310be761fbccd2cd`); #1684 remains open for recovery and intermittent-delivery diagnosis. [#781](https://github.com/AuriaLABS/PulseDAG/issues/781) remains NO-GO.

## Parallel engineering objectives — 2026-12-05

Owner-requested maintainability and security work, tracked in the first-network cleanup and delivery programme (#1524, #1468). These objectives do not replace consensus, PQC, native recovery or launch gates.

| Objective | Priority | Proposed engineering target |
| --- | --- | --- |
| [ENG-01 — P2P and daemon modularization](https://github.com/AuriaLABS/PulseDAG/issues/1621) | P1 | Initial extraction by 2027-01-15; complete before 2027-03-12 integration freeze. |
| [ENG-02 — Native codec and P2P cargo-fuzz](https://github.com/AuriaLABS/PulseDAG/issues/1622) | P0 / T0 | Initial harness by 2027-01-15; final format and P2P evidence by 2027-02-26. |
| [ENG-03 — Subsystem CI consolidation](https://github.com/AuriaLABS/PulseDAG/issues/1623) | P1 | Inventory by 2026-12-18; phased rollout by 2027-02-12. |

- ENG-01: extract bootnode/discovery, sync/GetBlock and gossip/relay responsibilities from the P2P library and split daemon startup, services and lifecycle from its entrypoint. Preserve public interfaces, authentication, bounded resources, wire behavior and startup/shutdown semantics; use small reviewed PRs and existing recovery regressions.
- ENG-02: isolate pinned cargo-fuzz/libFuzzer harnesses for the actual native canonical binary decoder and untrusted P2P messages, including GetBlock framing. Seed with golden and malformed vectors; enforce bounded decoding, round-trip and fail-closed invariants. Require exact-candidate PR smoke and longer campaign evidence with reproducible crash artifacts and no unresolved reproducible crashes, hangs or unbounded allocation before testnet GO.
- ENG-03: consolidate into a small set of subsystem workflows (quality/build, consensus/monetary/crypto, network/recovery, storage/checkpoints, wallet/API, security/release) where practical. Preserve all required checks, independent security gates, named tests, OS/toolchain matrices, evidence artifacts and scheduled long tests. Retire old workflows only after old/new parity and branch-protection validation; report measured runner usage and latency.

These are proposed delivery dates, not launch authorization. The conditional public-testnet target remains 2027-03-31; unresolved T0 failures require NO-GO. Testnet and mainnet remain NO-GO, monetary mining OFF and contracts INACTIVE.

## Rebaselined first-network delivery targets — 2026-12-04

The original 2026-12-06/08/15/20 checkpoints and December 31 public launch target are superseded by this conditional engineering estimate. Mandatory hybrid monetary authorization from genesis adds consensus-critical implementation, wallet, resource limits and checkpoint work. Do not build an Ed25519-only public writer as an interim product.

| Target | Evidence required |
| --- | --- |
| 2026-12-18 | **Decision checkpoint complete.** The owner approved [GD-01..08 and PQ-01/02/04, revision 1](NATIVE_V3_DECISIONS_20261218.md) for integration. ML-DSA-65 pin and independent vectors checked. K=32 and eight parents remain experimental. Public freeze, implementation and release checks stay open. |
| 2026-12-19 | **[GD-08 monetary authority](MONETARY_POLICY_V3_0_0.md#gd-08-monetary-authority) approved and authorized.** Complete the production writer, verify replay and rollback, and bind the authenticated network identity. Monetary mining remains off. |
| 2027-01-15 | Pinned dependency and real hybrid signing/verification with independent vectors, downgrade/cross-chain negatives, bounded codec and wallet/key custody foundations (PQ-02..05). |
| 2027-02-12 | Native hybrid transaction/reward admission and deterministic multiparent replay, atomic accepted writer and rollback; hybrid-only outputs and coinbase (PQ-06/07). |
| 2027-02-26 | Hybrid checkpoint trust, resource/fee limits and benchmark/DoS evidence; authenticated daemon recovery binding (PQ-08/10). |
| 2027-03-12 | Exact candidate offline node/miner/wallet and >=32-block five-daemon hybrid recovery including isolation, prune/restart/rejoin; separate identities, signed state and supply equivalence (PQ-11/T0). |
| 2027-03-26 | Exact integrated security, packaging, operator and T0 review; all PQ-01..08/10..11 and other launch gates independently evidenced. |
| 2027-03-31 | Conditional public testnet target, only following explicit GO_PUBLIC_TESTNET on #781. April contingency if evidence slips. |

This estimate assumes sustained engineering availability and parallel work with review capacity; neither staffing nor CI duration is guaranteed. Re-estimate weekly and move milestones rather than waive invariants. Complete PQ-09/12/13/14 and remaining M0 evidence during public testnet; mainnet cannot precede >=30 meaningful consecutive public-testnet days and separate GO_V3_MAINNET. A late May–June 2027 planning window is illustrative, not a commitment. No private deployed network, no classical-only public fallback, monetary mining OFF and contracts INACTIVE until applicable authorization (contracts stay INACTIVE throughout v1.0.0).

## Public testnet before mainnet — no mandatory private rehearsal (owner decision 2026-11-08)

**Sequence:** (1) finish minimum safe public-testnet bootstrap; (2) obtain an explicit `GO_PUBLIC_TESTNET` decision on #781; (3) **launch public testnet as the FIRST live native-v3 monetary-mining environment**; (4) use the live testnet to verify actual CPU mining, rewards, fees, UTXO, signed transactions, consensus convergence, forks/reorg, prune/restart, 500ms cadence, adversarial load, monitoring and recovery; (5) collect >=30 consecutive days of meaningful public evidence; (6) obtain separate `GO_V3_MAINNET` after all production gates. A separate private rehearsal network and a pre-testnet production-style mining proof are **not** required. Ordinary unit/integration/CI tests may still run locally; they are not a separate network launch phase.

- **Minimal testnet entry gate:** freeze enough native-v3 GHOSTDAG/GD-08 monetary rules, admission, the replacement native PoW (#1628), consensus identity and chain isolation to safely admit or reject actual blocks and transactions; pass deterministic offline/CI smoke/regression checks for invalid work, inflation, duplicate spends, incompatible peers/config and contract activation. The full scale, long-duration, prune/rejoin, adversarial-multi-node and resilience evidence is **produced on testnet after launch**, not claimed in advance.
- **Testnet-only runtime:** implement a reviewed explicit network-identity-bound monetary-v3 testnet profile, with its own genesis, chain ID, signing/address domain, datastores, bootnodes, wallet keys and endpoints. Retain mainnet denial until a later distinct #781 decision; reject cross-network peers, signatures, sidecars and accidental activation. Do not bypass existing fail-closed startup guards simply by changing config.
- **Testing policy:** test coins are worthless and never migrate to mainnet; published resets, chain upgrades and incident procedures are permissible on testnet, and material resets interrupt any uninterrupted acceptance clock. Testnet users must be told it is experimental. Publish node/miner/wallet interfaces, monitoring and a security contact appropriate to public exposure.
- **Launch state:** `GO_PUBLIC_TESTNET` must be tied to exact source/artifact/config/network identity and operations responsibility. Initial genuine monetary block production, signed transfer/reward reconciliation and multi-node convergence are **post-GO public-testnet tests**. No private monetary rehearsal is required or authorized by this planning change.
- **Contracts:** all v1.0 public network deployment/execution/state transitions and contract RPC remain **INACTIVE** and fail closed. The bounded core can remain under development while testnet runs; `CONTRACT_IMPLEMENTATION_READY` (#1333) is mandatory for final mainnet GO, not for opening testnet.
- **Current state:** public testnet **NO-GO**, mainnet **NO-GO**. `monetary_v3` startup currently rejects; changing the roadmap does **not** deploy a testnet, turn on mining or waive CI/security. Require a tested testnet-only activation path before real testnet startup.

Track public-testnet delivery on #1418 and approval on #781; use `docs/runbooks/V1_0_0_TESTNET_FIRST_LAUNCH.md` (PR #1417).

## Pre-mainnet smart-contract readiness with full v3.0 non-activation (decision 2026-10-21)

**Required prelaunch implementation deliverable:** the **defined core smart-contract stack** must be functionally complete, code-reviewed, adversarially tested and reproducibly marked `CONTRACT_IMPLEMENTATION_READY` for an exact candidate before the public **mainnet** launch. Implementation readiness does **not** authorize live deployment or execution. The acceptance ledger is [#1333](https://github.com/AuriaLABS/PulseDAG/issues/1333); the sole record for separate public-testnet and mainnet GO decisions remains [#781](https://github.com/AuriaLABS/PulseDAG/issues/781).

- [ ] Freeze versioned **core** scope (canonical Contract Transaction v3, bounded PulseScript compiler, deterministic VM, required contract state/resource/fee handling and defined offline integration), with explicit exclusions for optional Based Apps, PulseProgs, generic ZK and unrelated advanced extensions.
- [ ] Finish the core implementation and run deterministic positive/negative, cross-implementation, performance-budget, reorg/restart/pruning, parallel-conflict and fuzz/security suites **in offline or explicitly isolated development harnesses**.
- [ ] Build the exact release candidate reproducibly and record core version, artifact/tree hashes, readiness evidence and any documented limitations; `READY` remains **NOT PROVEN** until these checks pass.
- [ ] Keep `contracts_enabled=false` **mandatory** for all v1.0 mining/consensus modes, including isolated pre-mainnet monetary-v3 mining. No ordinary CLI flag, config, stored sidecar, replay, restart, peer, contract-bearing block or public RPC may activate a contract.
- [ ] Prove **non-interference** across active UTXO/DAG replay, native PoW/work, accepted block ordering, reward/fees, state roots, mining-template/P2P, node startup, RPC, wallet and package behavior by comparing contract-inactive candidate to a verified baseline with the same non-contract inputs.
- [ ] Complete core readiness and inactive-boundary acceptance before #781 **mainnet** GO; public testnet requires the independently proven INACTIVE boundary but may start before the bounded core is implementation-ready. Contract *activation*, public deploy/execute endpoints and general VM consensus remain **out of v1.0.0** and require a later separately versioned upgrade and dedicated GO.

The previously accepted option to ship **partially implemented core contracts** is superseded. However, unfinished **optional** proof/application extensions are not misrepresented as part of a complete core. If mandatory core readiness cannot be proven by release freeze, the status is DELAY/NO-GO or an explicit separately recorded scope decision, not a fabricated readiness pass.

## Thesis

PulseDAG 1.0 is the Pulse Layer: high-cadence UTXO money, a DAG-derived clock, bounded covenant templates, and verifiable settlement. L1 does not execute unbounded applications.

Activation intent for the v1.0.0 candidate genesis:

- `contracts_enabled=false` remains mandatory;
- `covenants_enabled` may be true only for the frozen template set defined here;
- **Live** PulseVM/PulseScript execution and generic ZK verification stay out of release 1.0.0; the **dormant core implementation** of bounded PulseScript/VM is required READY before mainnet (#1333), with separately versioned activation later.

## Non-negotiable principles

- Consensus determinism and fail-closed validation remain primary.
- Miner remains external. No pool, vardiff, share accounting, or payout logic in `pulsedagd` or the official miner.
- CPU mining is the launch-supported production mining path for v1.0.0. NVIDIA/AMD GPU code may remain present, but physical GPU production support stays unadvertised and `GPU_MINING_NVIDIA_PASS` / `GPU_MINING_AMD_PASS` remain `NOT_CLAIMED` until separate physical validation is completed.
- Freeze native transaction/signing and UTXO semantics before testnet; reject unsupported formats.
- No EVM compatibility claim.
- No default high cadence without the measured envelope in Task P8 and the network acceptance program below.
- Freeze the replacement native chain-bound PoW preimage, target and retarget semantics under #1628/#1466; work from another network or KHeavyHash is not reusable.
- Planning text is not protocol identity. Inactive `contract_v3` / `covenant_v1` / `tx_v3` modules on `main` stay disabled until an explicit activation contract exists.

## Work items

These are active v3 work items. Each item remains independently gated and must not be inferred active from code presence alone.

Fail-closed matchers now exist on `main` for P1–P8 (PulseClock through measured envelope, plus explorer/wallet pulse views). Default admission stays inactive. That is not a 1.0 genesis, not `covenants_enabled=true`, and not a public-testnet clock start.

### Task P1 — PulseClock

Define a canonical pulse derived from the selected DAG:

- `pulse_height` bound to selected-tip `blue_score`;
- `pulse_time` as a robust aggregate of recent blue-set timestamps with anti-lie bounds;
- signing / API domain `PulseDAG:pulse:v1`;
- public `GET /pulse` (or equivalent) exposing height, time, uncertainty, and finality lag.

Covenant timelocks, based-app challenge windows, and application finality must cite pulse values, not wall clock.

Required evidence: adversarial clock-skew, partition, and parallel-tip cases produce identical pulse values after the same selected DAG.

### Task P2 — Declared access sets

Extend the future programmable transaction format with an explicit access set (read/write UTXOs and later covenant/asset keys).

The state scheduler applies non-conflicting transactions in parallel under canonical GHOSTDAG order. Conflicts reject deterministically. Arrival order must not change the accepted set.

Product metric: conflict-free transactions applied per pulse.

Use the frozen native transaction format and explicit activation; unsupported prototype formats are rejected.

### Task P3 — Covenant template freeze (no general VM)

1.0 may activate only versioned, statically bounded templates:

| Template | Purpose |
|---|---|
| `vault_v1` | cold storage with pulse delay and emergency path |
| `pay_stream_v1` | vesting / payroll by pulse |
| `htlc_v1` | atomic swap / bridge primitive |
| `multisig_m_n_v1` | treasury |
| `channel_v1` | off-chain state with on-DAG settle |
| `colored_utxo_v1` | native colored asset, one color per UTXO |

Out of 1.0 genesis: PulseVM, PulseScript, multidimensional gas as a general VM economy, PDT-721 / PDT-1155, generic proof-system activation.

Templates must be deterministic, resource-bounded, and unable to touch host time, network, filesystem, or randomness.

### Task P4 — Based Apps v0

L1 provides ordering, data/commitment availability, and settlement.

Minimum 1.0 profile:

- versioned application namespace;
- bounded data/state commitment in outputs or a data envelope;
- canonical order = GHOSTDAG order;
- challenge window measured in pulses;
- no hidden sequencer (any operator must be declared by the app profile).

Validity proofs and a general PulseProg runtime stay post-1.0.

### Task P5 — Reproducible chain product

Productize existing replay/evidence culture:

- `pulsedag verify --from-genesis` reconstructs selected parent, blue/red classification, UTXO, and state digest;
- emits a receipt bound to binary identity and chain identity;
- versioned authenticated snapshot manifests remain the bootstrap path.

A third party can lie about history; the receipt cannot.

### Task P6 — Mining identity without an in-node pool

- Use the native mining protocol (DAG-aware templates, selected tip, parallel parents).
- Publish work-certificate semantics as an optional UTXO/covenant so PulseDAG work can be proven and transferred without embedding pool software.
- Official Desktop remains first-class solo mining UX.

### Task P7 — Official user surface

1.0 is incomplete without:

- non-custodial wallet (extension and/or Desktop) for tx v2, `submission_id`, vault covenants, and PulseClock;
- explorer that renders the DAG (parents, blue/red, selected parent, pulse), not only a linear block list;
- Desktop as operator plus light wallet, not only a process supervisor.

No official custody wallet is claimed until the v3 user-surface gate is explicitly satisfied.

### Task P8 — Measured finality envelope

Collect cadence evidence (`~1s`, `500ms`, `250ms`) to publish:

- chosen public cadence;
- DAG width, stale rate, apply lag, miner fairness;
- `finality_depth(pulse)` under stated honest-hashrate assumptions;
- versioned `k` with an explicit activation rule. Silent `k` changes are forbidden.

## Explicitly out of 1.0.0

- Enabling **execution or deployment** of the general contract VM in the same genesis as first public mainnet identity; having a completed, verified but INACTIVE implementation in release artifacts is allowed only with proven non-interference.
- EVM compatibility.
- Pool/stratum inside the node or official miner.
- Shipping KHeavyHash, dual-algorithm admission, or fallback in the first public network; the replacement PoW is mandatory under #1628.
- Default high cadence without measured evidence.
- Representing NVIDIA or AMD GPU mining as production-validated before separate physical hardware evidence exists.
- Opaque treasury or reflection-style tokenomics in consensus.

## First-network delivery sequence

| Phase | In scope |
|---|---|
| Native baseline | GHOSTDAG/GD-08, chain-bound PoW/retarget, signed UTXO, atomic economic admission, rewards, maturity, fees and supply; daemon, CPU miner, wallet, P2P and isolated testnet identity |
| Public testnet entry | Exact-candidate minimum offline safety, public attack-surface controls, operator ownership, independent GO_PUBLIC_TESTNET |
| Public testnet | Genuine blocks, signed transfers, distributed recovery, stress, pruning, cadence, at least 30 meaningful consecutive days |
| Mainnet acceptance | Independent production identity, all applicable exact-candidate production gates, bounded contract core READY but INACTIVE, independent GO_V3_MAINNET |
| Later upgrades | Separately approved activation of programmable functionality and optional extensions |

## Native network and production acceptance program

The following requirements consolidate the former scale/resilience work. Scope and timing follow #781, #794 and the testnet-first runbook; do not infer that a requirement is implemented or passed.

- **P2P (#1034/#1465):** authenticated parent-aware body-on-demand retrieval, peer scoring/diversity, inbound/outbound quotas, eclipse/flood resistance, per-peer CPU/RAM/disk/bandwidth budgets, bounded churn and penalties, compact DAG reconstruction with identical full validation and measured propagation/bandwidth.
- **State (#1367):** authenticated versioned snapshot/state commitments, resumable bounded chunk transfer, pruning-aware frontier, clean catch-up, poisoning/incompatibility rejection, restart and full-replay equivalence, bounded storage.
- **Mempool and fees:** deterministic fee-rate estimation, hard limits, eviction/expiry, replacement, ancestor/descendant/package bounds, conflict handling, anti-spam, restart and reorder reconciliation.
- **Mining (#1037):** external miner; versioned jobs, sequence IDs, notification, invalidation/target updates, parallel-parent templates, stable submission IDs, accepted/rejected/stale/unknown-finality classification, reconciliation, bounded backpressure and telemetry.
- **GPU (deferred physical acceptance):** CPU oracle; NVIDIA and AMD golden parity, nonce/target/endianness/overflow boundaries, device isolation, nonce partitioning, recovery/reconnect and telemetry; profile kernels and long soaks before any production claim. No GPU consensus shortcut; CPU is the required launch path.
- **Cadence and replay (#1039):** approximately 1s/500ms/250ms measurement points, propagation/orphans/DAG width/state-apply/database amplification/template freshness/submit/stale/finality/fairness; choose measured envelope. Replay at least 1,000,000 blocks with identical parents, blue/red, order, transaction outcomes and UTXO roots across arrival permutations, forks, snapshots, pruning and restarts.
- **API/operations (#1039/#1050):** bounded versioned public RPC/API, schema, errors, IDs, pagination, rate limits and event streams; private admin interfaces. Monitor node/miner/storage/network health. Automated chaos covers node/miner loss, disk pressure, packet loss, seed loss, partitions, clock skew, orphan storms, RPC load and recovery; record timeline, metrics, digests and outcomes. Future upgrades of the deployed network require capability negotiation, canary, explicit activation and safe rollback/downgrade refusal; no compatibility with never-deployed prototypes.
- **Release/security (#1047/#1048):** locked reproducible or independently verifiable builds, SBOM, provenance, signed manifests, dependency audit, least privilege, clean-machine native smoke, exact artifact/config hashes; wallet custody and network separation (#1046/#1049).
- **Mainnet distributed validation (#1040):** at least 25 nodes/16 CPU miners, diverse failure domains, adversarial partitions/churn/seed loss/stale work/target changes/pruning/rejoin/upgrade/load, convergence without unexplained state divergence; at least 168 contiguous hours on one unchanged production candidate, plus at least 30 consecutive days meaningful monitored public testnet. Record and resolve launch-blocking incidents. Physical GPU evidence remains separately gated.

## Programmability engineering boundary

Bounded contract core readiness before mainnet is governed by #1333. Preserve canonical contract transaction serialization/signatures/domain binding and resource limits; reproducible typed PulseScript compilation, exact integer/overflow semantics and golden vectors; deterministic VM with instruction/memory/stack/call/state limits, no host I/O/time/randomness; canonical read/write conflicts and rollback, deterministic fee/state accounting, replay, fuzzing and differential security tests. Contract state, events, fees and RPC must not interfere with the active monetary network.

Covenant/application features require explicit independent scope and admission rules; nothing here authorizes contract execution, deployment, state transitions or public contract RPC in v1.0.0. Optional Based Apps, PulseProgs, ZK verification, advanced assets/token standards and public programmable-fee/contract runtime are later-version research or activation work. Future activation needs version/domain and proof limits, resource metering, supply/state replay, bounded APIs, adversarial tests, separately approved network activation, rollback and dedicated burn-in. No previous-version prerequisite release exists.

## Acceptance demo (planning bar, not a release gate)

The v1.0.0 candidate is not differentiated until a short demo can show:

1. two non-conflicting transactions land in parallel blocks and both apply;
2. a vault covenant moves only after N pulses and is visible in the explorer;
3. a based-app commit settles when the pulse finalizes it;
4. a clean machine runs `pulsedag verify` and matches the published state digest;
5. a non-core user sends value with the official non-custodial wallet.

## Authorization

This document governs the active PulseDAG 1.0.0 candidate line.

- `VERSION` and Cargo workspace identity are `v1.0.0` / `1.0.0`; the sole supported network protocol is native-v3.
- It does not start public-testnet operation or authorize either public-network launch. The 30-day testnet evidence clock starts only after an authorized and evidenced public testnet is running.
- It does not activate smart contracts or high cadence merely because the repository now has v3 identity.
- Every launch-affecting claim must be backed by exact-SHA v3 evidence.

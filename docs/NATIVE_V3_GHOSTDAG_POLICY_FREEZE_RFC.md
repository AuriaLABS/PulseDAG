# Native-v3 GHOSTDAG consensus policy freeze — decision record (UNAPPROVED)

**Status: OPEN RFC / NO CONSENSUS FREEZE.** Active tracking: [#1466](https://github.com/AuriaLABS/PulseDAG/issues/1466) (native authority), [#1410](https://github.com/AuriaLABS/PulseDAG/issues/1410) (GD-08), [#1367](https://github.com/AuriaLABS/PulseDAG/issues/1367) (checkpoint). Historical #1309 is closed; closure is not a consensus freeze. This document supplies reviewable decision questions and fixture contracts, **not** adopted network constants, canonical protocol rules, or permission to activate mining.

**PoW migration update (2026-12-17):** The owner selected PulseHash matrix v1.1 / Q64 / D=8 for the first public network on 2026-12-16. Historical KHeavyHash fixtures and references below document earlier experiments only; they are not acceptable public work. #1752 integrates the explicit selected-proof verifier under the study/test gate. Full authenticated native consensus and storage callers must transition to the sole selected proof, regenerate the signed multiparent corpus and bind the authoritative atomic GD-08 transition. The Q64 study work rule does not freeze production K, reward/finality or monetary order. See [selection review](POW_PULSEHASH_SELECTION_REVIEW.md) and #1628/#1466.

**Launch-plan change (2026-10-21):** An independent human/third-party code audit is **not a mandatory v3.0.0 milestone or GO checkbox** under the project owner's decision; see archived [#1305](https://github.com/AuriaLABS/PulseDAG/issues/1305). The protocol owner may review their own code, but that is **self-review, not independent validation**. Objective safeguards remain mandatory: explicit versioned consensus-policy freeze, independently reproducible golden vectors, checked arithmetic and invalid-ancestry rejection, exact-candidate security/dependency assessment, adversarial/production tests, and formal #781 GO. Removing an external reviewer increases residual risk and does **not** approve native monetary mining, relax fail-closed behavior or activate smart contracts.

**Revised launch sequence (owner decision 2026-11-08, #781/#1418; supersedes the historical 2026-10-21 private-rehearsal plan):** Native-v3 monetary mining must first complete local/offline/CI validation of GD-01..08, authenticated PoW/retarget, signed UTXO/fees/rewards and testnet-specific identity/runtime isolation **without starting a live network**. After explicit `GO_PUBLIC_TESTNET` on an exact approved candidate, the **public testnet is the first live monetary-v3 network** for real block/reward/UTXO/reorg, multi-node, pruning/restart and adversarial evidence; there is **no mandatory separate private monetary rehearsal chain**. Mainnet requires a **separate** `GO_V3_MAINNET` after at least 30 consecutive days of meaningful public-testnet evidence and final production gates. Neither GO has been granted. The existing `monetary_v3` startup and persisted sidecar guards remain fail-closed until a separately reviewed, network-bound implementation/GO. Smart contracts remain INACTIVE throughout v3.0.

**Smart-contract implementation versus activation (owner decision 2026-10-21):** The bounded **core implementation must be complete, reproducibly tested and READY before mainnet** as tracked by [#1333](https://github.com/AuriaLABS/PulseDAG/issues/1333); it need not be declared READY before the earlier public testnet GO. Deployment/execution/state transitions stay **INACTIVE** on both public testnet and mainnet, regardless of implementation readiness. These are **separate acceptance states**: core compiler/VM tests run offline in a controlled harness, **not** as network activation. The core must be proven non-interfering with native-GHOSTDAG selected-parent, monetary PoW/blue-work, block ordering, state roots, reward and UTXO replay, P2P, startup/restart and miner templates. Do not count a code-complete VM as an activated consensus feature or waive any #1466/#1410/#781 gate.

Read with [GHOSTDAG_SELECTION_DESIGN_SPEC.md](GHOSTDAG_SELECTION_DESIGN_SPEC.md), [GHOSTDAG_SELECTION_MULTI_PR_PLAN.md](GHOSTDAG_SELECTION_MULTI_PR_PLAN.md), and [ROADMAP_V3_0_0.md](ROADMAP_V3_0_0.md). Their general or v2-era proposals do not, on their own, freeze new `BlockHeaderV3` monetary consensus rules.

## Evidence already merged, but not authoritative selection

| Merged PR | Native-v3 capability | Explicit limit |
| --- | --- | --- |
| #1308 (`61d053391c1bac0130bf6b1e98ef187e9d678b24`) | Authenticate a complete, bounded, multiparent nanosecond-header DAG back to independently frozen, unmined genesis, including KHeavyHash on every non-genesis ancestor | Does not derive selected parent, accepted transactions, or work |
| #1310 (`c10e8219a9380a0fc4b8ea972543bce733b26e83`) | Given a **comparison** parent, calculate union of other parents' inclusive pasts minus its inclusive past | Does not authenticate which comparison parent wins or choose a blue/red/order policy |
| #1311 (`16eedbf684b4d8785162e90748b5c889d76e8b14`) | Classify two reachable headers as equal, ancestor/descendant or graph-incomparable (anticone) | Does not specify K, classify blues or reds, or derive blue-work |

The above use **local diagnostic caps** of 128 reachable headers, 2,048 edges and 64 supplied roots. They reject incomplete or pruned ancestry. Do **not** silently promote these local diagnostic budgets into production consensus limits, and do not treat an authenticated graph as an authenticated selected chain.

### Existing source behavior which MUST NOT silently become v3

- `selection_v2::compare_selection_scores_v1` orders stored `blue_work` (`u128`), then committed `blue_score`, then height, then lexically **lowest** hash; `calculate_selected_parent_v1` reads `ChainState.dag.blue_work` and seconds-based `types::Block`.
- `ghostdag_v1::GHOSTDAG_V1_K` currently equals **2**. This is a **v1 value**, not a decided native-v3 K.
- `ghostdag_v1::derive_score_work_v1` computes selected-parent work + 1 + count(merge-set blues), with saturating arithmetic; it **does not weight by compact PoW target** and is not sufficient proof of overflow-safe monetary-v3 work.
- `BlockHeaderV3` commits to nanosecond timestamp, parent hashes, compact target (`difficulty`), nonce, `blue_score` and height. Canonical v3 header hash and chain-bound KHeavyHash work digest are different artifacts. `pow_v3::validate_v3_pow_target` rejects noncanonical or out-of-bounds compact targets. A valid digest does not prove correct selected-parent or cumulative work.
- The current `network_block_v3`/`state_replay_v3` legacy-block pathways are **not** a native-v3 acceptance/replay pipeline. **Startup defense is merged (#1313, `d74a749b517aec5a9aaa508b4b8ad4e621110bec`):** explicit `PULSEDAG_PROTOCOL_CONSENSUS_MODE=monetary_v3` is rejected by the startup mode parser **before** `Storage::open`; a previously persisted monetary activation sidecar (or malformed record) is rejected **immediately after** opening RocksDB, **before** any snapshot command, chain/runtime restore, P2P/RPC or mining. Its real-RocksDB regression and 20/20 exact-head CI passed. It would be incorrect to claim that stored sidecars are rejected before the database is opened; the guard is explicitly post-open. It would also be incorrect to claim this safety fix activates or implements native 500ms consensus. Historical PR #1276 is **CLOSED UNMERGED** and supplies no production-runtime readiness evidence.

## Mandatory versioned protocol decisions (not yet approved)

The [18 December integration record](NATIVE_V3_DECISIONS_20261218.md) gives one concrete GD-01 through GD-08 proposal, the K=32 D=8 comparison, the hybrid dependency review and the remaining public-network evidence. The earlier unscaled work and KHeavyHash examples below are historical controls.

| ID | Decision requiring explicit protocol-owner approval | Completion artifact |
| --- | --- | --- |
| V3-GD-01 | Exact consensus identity, activation/version domain, genesis identity and migration rule; forbid implicitly inheriting v1 metadata | Frozen versioned specification + network-specific genesis vectors |
| V3-GD-02 | GHOSTDAG `K`, eligible parent count, merge-set, anticone and total validation work budgets; precise reject/defer behavior | Numeric constants and adversarial bound tests |
| V3-GD-03 | For each non-genesis header's canonical difficulty target, define its **own** integer work contribution: units vs target-weighted policy; use explicit integer widths, division/rounding, genesis contribution and checked overflow | Mathematical formula and independent cross-language vectors. Do **not** assume `2^256/(target+1)` or unit work is approved |
| V3-GD-04 | Deterministic topological evaluation and selected-parent score with all tie-break fields; all required values must be recomputed from verified ancestors, never trusted from persisted maps | Pseudocode + equal-work/score/height/hash tie vectors |
| V3-GD-05 | Exact candidate merge-set **order**, blue/red anticone rule (including whether comparison is strictly `< K`), tie order and status of a red block. Parent-relative lexical set output alone is not an order | Independent ordered blue/red golden fixtures |
| V3-GD-06 | Expected `BlockHeaderV3.blue_score` derivation and equality check, cumulative blue-work recurrence and relation between the two (including `u64`/`u128`/wider integer overflow) | Checked arithmetic specification + reject-on-overflow tests |
| V3-GD-07 | Use independently derived selected chain for nanosecond retarget/20-sample window, oldest sampled ancestor and independently proven pruning/snapshot boundary | Near-genesis, oldest-window, missing/pruned-history and restart vectors |
| V3-GD-08 | Deterministic DAG total ordering and monetary state transition, duplicate UTXO/fee/reward handling, transaction-bearing native envelopes | Two-independent-implementation replay and conflict vectors |
| V3-GD-09 | Production DoS budgets, orphan and out-of-order arrival behavior, on-disk schema identities, atomic restoration and network admission order | 500ms ≥25-node/16-miner adversarial evidence and restart/rollback tests |
| V3-GD-10 | Exact-release security evidence, proven native-v3 production runtime and formal launch authorization; no mandatory outside-auditor sign-off | Exact source/tree/artifact identity, tested native 500ms runtime and security/reachability evidence; #781 formal GO (historical #1276 closed unmerged) |

**Freeze requires the named protocol owner to record and approve, for each ID, a chosen rule, alternative rejected, rationale, exact spec hash/revision, reproducible cross-implementation vectors and evidence of verification.** An external auditor is not required for this record. Until the owner explicitly approves the protocol rules and evidence, all IDs remain open. Work on purely diagnostic helpers may continue without adopting unresolved policy.

## GD-08 decision register: economic ordinal and red blocks

Status: **OPEN, not a frozen consensus rule**. The existing all-position sibling trial (#1548, #1550, #1554) and the new authenticated-order schedule comparison (#1557) are evidence for evaluating alternatives, not approval.

| Candidate | Economic ordinal | Scheduled subsidy | Main risk |
| --- | --- | --- | --- |
| All ordered non-genesis blocks | Every canonical position advances economic time, including red positions | One scheduled increment per position | A wider or intentionally red-heavy DAG may accelerate economic time and reward non-blue work. Quantify before adoption. |
| Selected and blue positions only | Red positions remain in the authenticated order but do not advance the economic ordinal | Zero scheduled subsidy for red positions; eligible positions receive the next increment | Red eligibility and incentives differ; transaction/fee handling and branch reorganization must be specified, not inferred from zero subsidy. |

Both candidates use the same frozen zero-issuance genesis, integer emission curve and cadence input; neither uses header height as economic time. For an actual authenticated K=0 sibling merge with two prefix blocks, two competing siblings and one join, the first alternative has five non-genesis economic positions, the second four. The proposal must bind the selected alternative to an explicit policy/version, rather than rely on a default. The approved economic schedule must conserve the exact cumulative issuance at its canonical score; fees are transfers, never new issuance.

Before approval in #1410:

- Compare independently derived order, eligible positions, exact issuance, fee ownership and UTXO/reward roots for genuine nested multiparent DAGs, with K boundary cases and permuted arrivals.
- Decide explicitly whether red ordinary transactions are evaluated or excluded, and if evaluated, which eligible miner receives their accepted fees. Rejected/duplicate transfers earn zero fees; no implicit burn, treasury allocation or fee creation.
- Define deterministic conflict/reorg semantics and the mature-prefix finality boundary; checkpoint authentication must commit to policy, order, state, pending reward and rollback boundary. Reject pruned history without independently authenticated authority.
- Benchmark red-heavy and adversarial DAGs against the 500 ms economic-time target. A supply cap alone does not prove emission timing or incentive safety.
- Record the protocol-owner decision, rationale, exact versioned bytes and independent vectors. No authorization for testnet runtime or mining is implied.

## Fixture contracts for independent implementations

All actual hash/PoW fixture files must fix chain ID, independent frozen nanosecond genesis hash, canonical `BlockHeaderV3` bytes, nonce, compact target, KHeavyHash digest, parent sets, expected scores/work, and exact error category. Symbolic letters below are **not** cryptographic test vectors; each fixture must first be materialized as PoW-valid headers with parents sorted by their real hashes.

- **K-neutral ancestry:** `G -> A`, `G -> B`, `A,B -> M`. `A` and `B` are incomparable; `A` is an ancestor of `M`; equality is separate from anticone.
- **K-neutral merge set with COMPLETE edge list:** exactly `G -> A`, `G -> B`, `{A,B} -> M`, `A -> A2` and `B -> B2`, where each arrow is a **direct parent link** and the parents of `A`, `B`, `M`, `A2` and `B2` are respectively **only** `{G}`, `{G}`, `{A,B}`, `{A}` and `{B}`. There are no intermediate or additional cross edges. The immediate candidate parents are `{M,A2,B2}` (sorted by their actual canonical hashes in implementation). Relative to `M`, the merge set is `{A2,B2}`; relative to `A2`, it is `{B,M,B2}`; relative to `B2`, it is `{A,M,A2}`. These are **sets, not blue-ordered lists**.
- **K-neutral redundant-parent case:** `G -> A -> D` with comparison parents `A,D`: relative to `D` merge set is empty; relative to `A` it is `{D}`.
- **Full-closure diagnostic authentication negatives (#1308/#1310/#1311 only):** correct header SHA but invalid KHeavyHash on an unselected side branch; forged height-zero root; wrong chain ID; missing *any* required ancestor (including the 21st ancestor **only when the full-closure verifier is the function under test**); noncanonical parent order/duplicate; inconsistent height or nanosecond timestamp; **querying** an otherwise valid but unreachable extra map block in the #1311 pair-relation API (must fail), while an **unqueried** extra map entry is allowed and must not cause #1308's root-reachable full-closure verifier to reject; above-budget complete closure. **Do not** extrapolate the 21st-ancestor failure to the separate 20-sample retarget helper, which can validly stop its bounded sample walk there; pruning-boundary authenticity for production remains V3-GD-07 **unapproved**.
- **Policy-sensitive fixtures still BLOCKED:** equal cumulative work with unequal count/height/hash; different compact targets with different blue scores; anticone precisely at and just over `K`; candidate permutation, restart, pruning and record replay; overflowing accumulated work; v2/v3 cross-version divergence.

For every approved fixture, verify independent implementations on at least two different runtimes and report header hash, work digest, selected parent, ordered merge blues/reds, selected tip, derived blue score/work, ordering digest, accepted/rejected UTXO set and error code (or explicit `N/A` before that stage). Never report placeholder values as passing golden vectors.

### Independent symbolic topology reference (diagnostic only)

A separate, Python-standard-library implementation of the **graph-only** ancestry and parent-relative merge-set algebra is checked with:

```bash
python3 scripts/native_v3_topology_oracle.py --self-test docs/fixtures/native_v3_symbolic_topology.json
```

The fixture covers fork/join, redundant and single-parent cases; validates expected pair relations and sorted *set* results; rejects cycles, absent reachable parents, duplicate roots/parents, forged symbolic genesis and over-limit complete closures; tolerates unrelated **unqueried** map entries; rejects an **unreachable queried** block. It repeats computations with reversed input-map and candidate-root order. The bounded 128-header/2048-edge/64-root values are existing **diagnostic limits, not protocol constants**.

**Additional exhaustive K-neutral reference (#1324):** the same `--self-test` enumerates every 315 nonempty-earlier-parent DAG on the five symbolic vertices `{G,A,B,C,D}` (genesis and four subsequent vertices) and all 15 nonempty candidate frontiers per DAG: **4,725 complete-closure comparisons**, **77,965 ordered pair ancestry/anticone relations**, and **10,080 specified-parent merge-set evaluations**. A separate integer-bitset dynamic program computes expected ancestor closure and set algebra without calling the DFS/inclusive-past reference being checked. Candidate-root and map insertion order permutations must agree. This is exhaustive **only for this constrained five-vertex symbolic family**, not a proof of full-size DAG safety, full Rust equivalence, blue/red score, `K` policy, cryptography or native monetary admission.

**Important:** symbolic labels `G,A,B,` etc. are not frozen chain-bound header hashes; this oracle performs **no canonical serialization, independent genesis commitment, KHeavyHash, target verification or reward-state replay**. Passing it is **not** evidence of valid PoW, authoritative selected-parent/K/blue-red/blue-work rules, monetary consensus or #781 launch readiness. That requires distinct authenticated native-v3 vectors, reproducible verification and the actual #781 technical/security gates; an external human audit is not itself a milestone.

## Implementation ordering after approval

1. Freeze V3-GD-01 through V3-GD-07 and approve independent integer-work/tie/anticone vectors. Do not implement an authoritative selector before this.
2. Add a **versioned, dormant** independently recomputed header-DAG scoring/classifier (fail closed for missing or over-budget history). Compare the committed v3 blue score against derived authority.
3. Authenticate retarget ancestry and its pruning proofs against the newly derived selected chain, never a caller-supplied map.
4. Introduce native transaction/reward/UTXO replay, atomic persisted DAG state, P2P/mined admission and 500ms end-to-end convergence with explicit code, security, adversarial and release-candidate checks (without an obligatory independent-auditor sign-off).
5. Preserve both currently merged **fail-closed boundaries**: explicit `monetary_v3` startup mode is rejected **before `Storage::open`**, and a persisted valid/malformed monetary sidecar is rejected **after storage open but before** any snapshot command, runtime restore, P2P/RPC or mining (#1313). Keep the real-RocksDB regression and pre-open mode-parser regression; never silently turn those safeguards into a network activation switch. Completing and verifying a real native-500ms production runtime remains a **separate unimplemented P1**. Historical #1276 is **CLOSED UNMERGED**, so its prior implementation proposal is not an accepted release gate. Smart contracts remain **INACTIVE**; #781 requires **separate** `GO_PUBLIC_TESTNET` first and `GO_V3_MAINNET` later, neither authorized.

**Planned stage after the previously listed implementation steps:** Complete exact-head local/CI safety gates first; freeze native-v3 policy/identity and testnet-only fail-closed runtime separately. After `GO_PUBLIC_TESTNET` (not before), run the first live monetary-v3 mining **on the public testnet** and collect real block production, fees/rewards, canonical replay, P2P/fork/prune/rejoin, security/adversarial and long-run evidence for at least 30 consecutive meaningful days. Only after additional final mainnet tests and a distinct `GO_V3_MAINNET` may an independently network-bound production protocol start. Neither launch is authorized today; this unapproved RFC still freezes no GD-01..10 constants.

**Do not merge a later PR that treats this unapproved RFC as the chosen policy.** It becomes normative only after a separate explicit freeze decision and protocol version/hash are recorded on [#1466](https://github.com/AuriaLABS/PulseDAG/issues/1466), which supersedes #1309.

# PulseDAG — technical whitepaper draft

**Revision 0.2 · 2026-12-18 · Draft for project review, not a released protocol specification**

Technical evidence baseline: `main@47b741847fe599fcd7868693120ad0bfabb2509d` (integration inventory updated 2026-12-20); this is not a fully validated release head. This document describes the intended first public network of the v1.0.0 software candidate using protocol v3. PulseDAG has never deployed a public network. There is no predecessor ledger or migration of balances. Public testnet and mainnet are **NO-GO**; monetary mining is OFF and smart contracts are INACTIVE. The normative source documents and exact candidate evidence take precedence over this overview.

## Abstract

PulseDAG is a proof-of-work cryptocurrency under development using a directed acyclic graph (DAG) of blocks, rather than requiring every block to extend a single linear tip. Its goal is to accommodate concurrent blocks while deriving a deterministic transaction order and auditable UTXO monetary state. The first-network profile combines PulseHash matrix v1.1 proof of work, a GHOSTDAG-style work-weighted ordering policy, and mandatory hybrid Ed25519 plus ML-DSA-65 authorization. Its economic design targets zero-allocation genesis and a capped, smoothly declining issuance schedule. These are engineering targets, not claims of achieved network throughput, energy efficiency, decentralization or security.

## 1. System architecture

| Component | Purpose | Status at this revision |
| --- | --- | --- |
| `pulsedagd` | Peer networking, validation, ordering, storage and RPC | Integrated development components; authoritative native monetary runtime not active |
| External CPU miner | Local search for a valid nonce against node-issued work | PulseHash offline/opt-in route integrated; canonical migration pending |
| Wallet | Construct and sign transactions outside the node | Hybrid codecs, address and signing foundations in tree; public economic integration pending |
| Native storage | Accepted membership, journal, checkpoint/replay and state | Snapshot reads, gated hybrid-frame verification, signed offline recovery and test-only writer safety integrated; authoritative writer pending |

The network must reject invalid or incompatible work before it can modify accepted monetary state. A peer can announce candidates but cannot select the verifier, target, trusted ancestry, reward policy or accepted-state root. All consensus-relevant values must be derived from authenticated local state and the versioned network profile.

## 2. Block DAG and consensus

A block can reference multiple parents. Acyclic ancestry, validity, canonical parent ordering and all necessary parent information must be established before scoring. A GHOSTDAG-style rule selects the preferred parent on the basis of accumulated work and deterministic tie-breaks. Bounded blue/red classification determines which concurrent blocks contribute to the selected work; this classification does not by itself establish transaction acceptance or monetary eligibility.

The proposed native authority must produce the same selected parent, classification, total order, selected tip, UTXO state and supply for the same valid block set, independent of arrival order or restart timing. Work selection, transaction ordering and monetary policy are distinct layers. A header's claimed score, a side branch or a fast wall clock cannot create issuance.

GD-01 through GD-08 and the remaining production constants, including K and reward settlement/finality semantics, must be frozen and independently reproduced before native public admission. The research corpus exercises separate K=3 and K=32 studies; neither is an adopted production parameter. See the [consensus decision register](NATIVE_V3_GHOSTDAG_POLICY_FREEZE_RFC.md) and [#1466](https://github.com/AuriaLABS/PulseDAG/issues/1466).

## 3. PulseHash proof of work

The owner selected **PulseHash matrix v1.1 with Q64 work and retarget damping divisor D=8** on 2026-12-16 and approved its canonical activation in #1809 on 2026-12-19; runtime activation remains pending. The construction uses domain-separated TurboSHAKE256 and an integer 64 × 64 matrix derived from a bounded effective chain ID. It uses established underlying primitives; the combined construction requires its own review. The chain matrix is derived once from authenticated identity, not from arbitrary peer header claims.

The proof input is the canonical, chain-bound v3 header preimage excluding the nonce. The nonce is eight little-endian bytes. The 32-byte result is compared as an unsigned big-endian integer to the full 256-bit target; equality is valid. Expected compact bits must be independently derived from validated ancestry. Block identity is distinct from the proof digest.

Work credit for a non-genesis blue block in the selected study is:

`floor(2^320 / (T + 1))`

where T is the decoded target; checked unsigned 512-bit addition accumulates credit. The D=8 study uses up to 20 selected ancestors, a target interval of 500 ms, a neutral band and bounded deterministic integer adjustments. A 500 ms protocol target is not an observed public block rate or transaction-confirmation guarantee.

The complete [proof specification bytes](fixtures/pulsehash_v1_1_study_spec.txt) and [D=8 work bytes](fixtures/pulsehash_v1_1_work_profile_d8.txt) have SHA-256 commitments recorded in the [selection review](POW_PULSEHASH_SELECTION_REVIEW.md). The study identities and genesis values cannot be copied into production. Runtime activation requires an authenticated manifest, a single canonical validator/miner path, new signed replay/checkpoint vectors and retirement of the active KHeavyHash paths. There is no dual-algorithm admission or fallback for either public identity.

Owner selection does not certify cryptographic security. Cheap verification and low energy per hash are objectives, but physical energy, specialized hardware and rented-hash concentration remain insufficiently measured. CPU mining is the required launch path; physical GPU support is separately gated.

## 4. Transactions and post-quantum authorization

The intended first network uses a UTXO model and requires both Ed25519 and ML-DSA-65 signatures over the same canonical chain-bound message. The tagged binary authorization format, stable unsigned transaction ID, signed witness identity and hybrid `pulseq1` address domain are defined in the [PQC decision register](PQ_DECISIONS.md). Classical-only spends, foreign chain signatures, malformed envelopes and invalid reward outputs must fail closed.

Hybrid signatures reduce reliance on one signature family but do not make an entire cryptocurrency quantum-proof. Quantum search, specialized hardware, network economics, implementation bugs, resource exhaustion and key protection remain material risks. See [PQC design](POST_QUANTUM_CRYPTOGRAPHY.md) and [PQ-13 mining risk study](POW_PULSEHASH_PQ13_STUDY.md). Internal PQ-specific review, reproducible negative tests, remediation and residual-risk disclosure are required; external human audit is optional under PQ-12, with other review gates unchanged.

## 5. Monetary design

The source [monetary policy](MONETARY_POLICY_V3_0_0.md) specifies:

| Parameter | Candidate value |
| --- | --- |
| Unit | PDG, eight decimal places |
| Hard cap | 1,000,000,000 PDG |
| Spendable genesis / premine / treasury / foundation allocation | 0 PDG |
| Emission | Deterministic normalized Q64 exponential decay |
| Half-life | Three economic years |
| Year one cumulative issuance | 206,299,474.01590026 PDG |
| Year three cumulative issuance | 500,000,000 PDG |
| Year six cumulative issuance | 750,000,000 PDG |
| Tail issuance | None |
| Ordinary eligible transaction fees | 100% to eligible reward recipient |
| Consensus burn | 0% |

The continuous reference curve is `S(t) = Smax * (1 - 2^(-t / 3 years))`. The implementation uses six-hour integer quanta, normalized decay and exact cumulative differences, not floating-point evaluation. Issuance is indexed by the canonical economic ordinal, not raw block count, header score or wall-clock time. Fees redistribute existing coins; only the scheduled subsidy creates supply. Reward maturity and settlement/finality rules must be enforced by the canonical evaluator.

The cap and economic fingerprints are policy inputs, not evidence that native GD-08 currently enforces the full monetary contract. Testnet coins have no real monetary value and never migrate to mainnet. No investment return, market price, exchange listing or network launch date is promised.

## 6. State, storage and network safety

The accepted-state boundary must exclusively own durable mutation. Evaluation binds an authenticated profile, exact prior generation/history, candidate, deterministic order, UTXO changes and monetary commitment. Before committing, the single serialized writer rechecks the previous accepted state and job freshness. Body, membership, consensus journal, state and supply are committed atomically before memory publication or broadcast. Uncertain persistence disables writes until durable recovery and independent replay.

Integrated snapshot/generation and test-only error/unwind experiments (#1748–#1750) do not establish production crash/power-loss safety. The opt-in CPU verifier (#1752), bounded hybrid frame validation (#1759), signed offline RocksDB recovery (#1764) and independent ordinary-spend accounting (#1766) extend the evidence without introducing a production writer. Recovered signed D=8 bodies also match four independent accounting reports (#1769). The bounded 32-position experiment (#1770) validates prospective claims, scheduled issuance and pre-maturity reserve conservation under both proposed red-block policies, without settling or spending rewards. Public attack-surface controls, bounded message decoding and admission, honest-peer recovery under saturation, checkpoint authentication and pruning must be validated against the appropriate exact candidate.

## 7. Launch and governance of protocol changes

No public network exists yet. The [roadmap](ROADMAP_V1_0_0.md) targets a conditional public testnet by 2027-03-31, subject to minimum offline/CI consensus, security and identity gates and an explicit `GO_PUBLIC_TESTNET` in [#781](https://github.com/AuriaLABS/PulseDAG/issues/781). Real mining, convergence, transfers, pruning, reorgs and adversarial behavior are tested on that authorized public testnet. Its reset and incident rules must be published before launch.

Mainnet requires its own identity, a separate `GO_V3_MAINNET`, at least 30 consecutive days of meaningful public-testnet evidence and all final production gates. The bounded smart-contract core must be ready before mainnet but contract deployment, execution, state transitions and public contract RPC stay INACTIVE throughout the v1.0.0 release using protocol v3. Any future consensus or activation change requires a separately reviewed version and decision.

## 8. Evidence and limits

- [PulseHash verifier #1752](https://github.com/AuriaLABS/PulseDAG/pull/1752): 44/44 observed PR workflows passed at `7279c0b88a98d59d36814eeec6574287b1d70dfb`; x86-64/ARM64 verifier and RocksDB tests passed. Post-merge CI is separate.
- [#1748](https://github.com/AuriaLABS/PulseDAG/pull/1748), [#1749](https://github.com/AuriaLABS/PulseDAG/pull/1749), [#1750](https://github.com/AuriaLABS/PulseDAG/pull/1750): offline job/reader pinning and test-only serialized writer failure/unwind regressions.
- [#1759](https://github.com/AuriaLABS/PulseDAG/pull/1759), [#1764](https://github.com/AuriaLABS/PulseDAG/pull/1764), [#1766](https://github.com/AuriaLABS/PulseDAG/pull/1766): bounded selected-proof hybrid frames, two signed D=8 histories recovered byte-for-byte, and independent ordinary-spend accounting. Both architectures agreed; synthetic balances and conflict results are not issuance, reward or policy approval. See [detailed scope](POW_PULSEHASH_SELECTION_REVIEW.md#hybrid-frame-decoding-and-signed-recovery-evidence--2026-12-18).
- [#1765](https://github.com/AuriaLABS/PulseDAG/pull/1765), [#1769](https://github.com/AuriaLABS/PulseDAG/pull/1769), [#1770](https://github.com/AuriaLABS/PulseDAG/pull/1770): historical K=1 spend corpus (separate legacy-proof fixture), four matching D=8 recovery/accounting reports, and 192 claim positions plus eight pre-maturity reserve summaries matching on x86-64 and ARM64. The D=8 reserve study covers at most 16 economic seconds; the candidate maturity delay is 3,600 seconds. These were historical comparison policies; #1810 later approves selected/blue-only economic time. This specific bounded experiment does not validate mature settlement, finality or live monetary admission.
- [#1771](https://github.com/AuriaLABS/PulseDAG/pull/1771), [#1775](https://github.com/AuriaLABS/PulseDAG/pull/1775), [#1777](https://github.com/AuriaLABS/PulseDAG/pull/1777): integrated claim-only atomic race/recovery, separate loopback HTTP receipt matched to reopened tip, and a distinct in-memory zero-issuance maturity/spend trial at positions 7,201/7,202. These separate fixtures do not establish end-to-end live admission.
- [#1772](https://github.com/AuriaLABS/PulseDAG/pull/1772): offline PulseHash vector generation and replay are independent of the historical KHeavyHash oracle; isolated regeneration matches unchanged fixtures and retains a separate historical negative control. This is not a switch of the active consensus or mining paths.
- The [GD-08 decision #1810](https://github.com/AuriaLABS/PulseDAG/pull/1810) approves selected/blue-only economic time and settlement (red bodies still require full validation). [#1792](https://github.com/AuriaLABS/PulseDAG/pull/1792) verifies a separate K=32 zero-issuance maturity/spend and RocksDB reopen study (45/45 PR workflows). [#1798](https://github.com/AuriaLABS/PulseDAG/pull/1798) issues two jobs from audited study state and the actual winning nonce in both K=3 and K=32 loopback profiles (46/46 PR workflows). [#1826](https://github.com/AuriaLABS/PulseDAG/pull/1826) binds the isolated maturity writer's validated transitions to the audited accepted base (24/24 PR workflows). None establishes the production monetary writer, general multiparent admission, actual power-loss durability or public mining.
- [#1754](https://github.com/AuriaLABS/PulseDAG/pull/1754), [#1756](https://github.com/AuriaLABS/PulseDAG/pull/1756): controlled saturation evidence workflow and negative-control timing fix; the [#1684 tracker](https://github.com/AuriaLABS/PulseDAG/issues/1684) remains open at this revision. [#1830](https://github.com/AuriaLABS/PulseDAG/pull/1830) subsequently integrated bounded recovery behavior; exact-candidate public evidence remains outstanding.
- [Delivery board #1468](https://github.com/AuriaLABS/PulseDAG/issues/1468), [PoW #1628](https://github.com/AuriaLABS/PulseDAG/issues/1628), [monetary authority #1466](https://github.com/AuriaLABS/PulseDAG/issues/1466), [PQC #1601](https://github.com/AuriaLABS/PulseDAG/issues/1601) contain the remaining acceptance criteria.

This is a technical draft for internal review. No benchmark or test fixture should be represented as measured public-network performance or launch authorization. Open implementation, security and identity questions must be reconciled in a final revision tied to the exact approved network candidate before public release.

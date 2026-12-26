# Roadmap v3.0 — Long-Lived Functional Core

v3.0 is not a marketing milestone. It is the first long-lived functional PulseDAG core that can run for years with stable node, PoW, external miner, P2P, sync, storage, snapshots, pruning policy, operator RPC, release evidence, and upgrade policy.

The v3.0 line must prefer durability, migration safety, reproducibility, and operator evidence over feature expansion. Each milestone below exists to reduce operational, consensus, sync, storage, or release risk before the next wider network commitment.

Smart-contract implementation and smart-contract activation are intentionally decoupled. Smart-contract code may be complete and production-ready in the v3.0 codebase, but smart-contract deployment and execution are not active protocol behavior at the v1.0.0 mainnet launch. Activation is reserved for a later protocol upgrade with a dedicated gate.

## Current first-network authority (2026-12-03)

The [first-network baseline](FIRST_NETWORK_BASELINE.md) and [active roadmap](ROADMAP_V1_0_0.md) supersede the historical prototype sequence below: no prior deployed network, migration obligation or mandatory private live rehearsal. The older version milestones below are historical engineering context only; not active release gates.

First-network PQC ([#1601](https://github.com/AuriaLABS/PulseDAG/issues/1601), PQ-01–PQ-14): mandatory Ed25519 AND ML-DSA-65 authorization from genesis, canonical binary encoding, wallet and coinbase `pulseq1`, native monetary replay, independently pinned hybrid checkpoints, bounded resource policy and local/CI five-daemon recovery with >=32 blocks and real hybrid transfers. PQ-01–08, PQ-10–11 are T0 blockers; PQ-09 (hybrid P2P), PQ-12 (mandatory internal PQC-specific security review; external human audit optional per 2026-12-11 owner decision in #1601), PQ-13 (quantum mining risk assessment), PQ-14 (release signatures) are pre-mainnet work. No historical migration or classical-only fallback. All checks require exact-candidate evidence; no launch or activation is authorized.

See [PQC implementation plan](POST_QUANTUM_CRYPTOGRAPHY.md) and [rebaselined delivery calendar](ROADMAP_V1_0_0.md#rebaselined-first-network-delivery-targets--2026-12-04). The conditional public testnet target is 2027-03-31 (April contingency); this supersedes the December 2026 delivery dates.

## Philosophy

- v3.0 is earned by evidence, not declared by version number.
- The core protocol, node lifecycle, storage lifecycle, and operator workflows must be stable enough to survive long-running public testnet use before v1.0.0 mainnet ships; no separately deployed private network is required.
- Release decisions must be reversible where possible, reproducible from artifacts, and backed by documented evidence.
- New features are subordinate to core stability until the stable core is proven.
- Compatibility claims must be narrow, implemented, tested, and documented.
- Feature readiness does not imply protocol activation; activation-sensitive features require an explicit activation decision.

## Long-term sequence

| Version | Purpose | Exit framing |
| --- | --- | --- |
| v2.2.12 | Full private-testnet rehearsal and hardening | Rehearsal evidence, runbook hardening, and multi-node/operator validation only. |
| v2.2.13 | Consensus/DAG safety audit | DAG invariants, deterministic selection behavior, validation safety, and compatibility-claim review. |
| v2.2.14 | Storage/replay/snapshot/restore/pruning hardening | Durable replay evidence, documented storage migrations, snapshot/restore proofs, and explicit pruning policy. |
| v2.2.15 | Sustained P2P multi-node rehearsal | Longer-running network churn, restart/rejoin, lag recovery, and multi-node convergence evidence. |
| v2.2.16 | Miner/node contract hardening | Stable external miner/node RPC contract; optional GPU backlog only if canonical and non-consensus-disruptive. |
| v2.2.17 | API/operator/security hardening | Public/operator/dev RPC boundary documentation, auth/rate-limit posture, and operator diagnostics. |
| v2.2.18 | Private-testnet RC | Final private-testnet release candidate evidence bundle and go/no-go checklist. |
| v2.3.0 | Private-testnet readiness decision only | Decision milestone; not an automatic public launch. |
| v2.4.x | Private-testnet stable line | Bug-fix and evidence-driven stability line for the private testnet. |
| v2.5.x | Public-testnet preparation | Public operator documentation, bootstrap policy, monitoring, release reproducibility, and support readiness. |
| v2.6.x | Public-testnet candidate and long soak | Candidate public network with long soak, incident tracking, rollback drills, and no unresolved Sev-1 consensus/sync incident. |
| v2.7.x | Protocol freeze | Freeze consensus, network, storage, miner contract, and RPC boundaries except for documented safety fixes. |
| v2.8.x | v3.0 release candidates | Reproducible artifacts, migration rehearsals, snapshot/restore evidence, final operator sign-off, and proof that smart contracts remain inactive. |
| v1.0.0 | Long-lived functional core | Stable core release intended to run for years; smart-contract execution remains intentionally inactive at launch. |
| Post-v3.0 activation | Smart-contract activation decision | Separate protocol upgrade with dedicated security, consensus, replay, migration, operator, and go/no-go evidence. |

## Milestone requirements

### v2.2.12 — Full private-testnet rehearsal and hardening

- Rehearse the completed private-testnet path across multiple nodes and operators.
- Capture evidence for block propagation, transaction relay, tip exchange, restart/rejoin, and catch-up behavior.
- Harden runbooks, dashboards, diagnostics, release evidence, and incident notation.
- Keep the milestone as rehearsal and hardening only; do not claim private-testnet readiness.

### v2.2.13 — Consensus/DAG safety audit

- Audit DAG invariants, deterministic tip/selection behavior, parent linkage, height/timestamp validation, missing-parent handling, and orphan adoption safety.
- Add replay/order-independence evidence where practical.
- Review all compatibility language and remove or qualify any unsupported Kaspa/GHOSTDAG claim.
- Treat consensus changes as safety fixes only and require test evidence for each change.

### v2.2.14 — Storage/replay/snapshot/restore/pruning hardening

- Validate deterministic node replay from persisted data.
- Document storage schema and migration policy, including incompatible-change handling.
- Prove snapshot creation, restore, and replay from restored state.
- Define pruning policy, retained data boundaries, restore expectations, and operator warnings.
- Capture evidence for corrupted or partial state handling where practical.

### v2.2.15 — Sustained P2P multi-node rehearsal

- Run sustained multi-node rehearsals with churn, delayed starts, restarts, temporary partitions, and rejoin events.
- Measure sync convergence, peer diagnostics, duplicate suppression, backoff, and chain-id isolation.
- Produce operator-readable evidence for lagging node recovery and multi-node final state agreement.
- Keep failure modes actionable through documented logs, metrics, and RPC responses.

### v2.2.16 — Miner/node contract hardening

- Stabilize the external miner/node contract for work retrieval, submission, error semantics, and operator diagnostics.
- Keep `pulsedag-miner` standalone and free of pool coordination logic.
- Document supported miner API compatibility expectations and deprecation policy.
- Track optional GPU work only as backlog unless the GPU path is canonical, deterministic at the contract boundary, and covered by evidence.

### v2.2.17 — API/operator/security hardening

- Document public, operator, and development RPC boundaries.
- Harden operator RPC behavior, error messages, rate-limit/auth expectations, and safe defaults.
- Review unsafe debug endpoints, sensitive fields, and accidental public exposure risks.
- Provide operator incident workflows that map RPC outputs to remediation steps.

### v2.2.18 — Private-testnet RC

- Assemble the private-testnet release-candidate evidence bundle.
- Verify multi-node, multi-miner, storage, snapshot/restore, pruning, replay, RPC, and release-artifact evidence.
- Close or explicitly waive non-blocking issues; do not waive Sev-1 consensus or sync issues.
- Produce a go/no-go checklist for the v2.3.0 readiness decision.

### v2.3.0 — Private-testnet readiness decision only

- Decide whether PulseDAG is ready for an official private testnet based on v2.2.12 through v2.2.18 evidence.
- Treat v2.3.0 as a decision and release-control milestone, not an automatic public launch.
- Publish the exact known limitations, operator requirements, rollback plan, and evidence index.

### v2.4.x — Private-testnet stable line

- Maintain the private-testnet stable line with conservative bug fixes and operator evidence updates.
- Avoid broad feature expansion that could destabilize consensus, sync, storage, or miner contracts.
- Track incidents, root causes, recovery times, and any required compatibility or migration notes.

### v2.5.x — Public-testnet preparation

- Prepare public-testnet operator documentation, bootstrap policy, monitoring expectations, and support channels.
- Verify release reproducibility and upgrade/rollback drills under private-testnet conditions.
- Define public communication, incident severity, and network reset policies before opening participation.

### v2.6.x — Public-testnet candidate and long soak

- Run a public-testnet candidate with a long soak period and explicit incident tracking.
- Require sustained multi-node and multi-miner evidence before promoting the line.
- Resolve Sev-1 consensus/sync incidents before moving toward protocol freeze.
- Exercise rollback, restore, and migration drills under public-testnet operating assumptions.

### v2.7.x — Protocol freeze

- Freeze consensus rules, P2P protocol boundaries, storage migration expectations, pruning policy, miner contract, and RPC boundaries.
- Permit only documented safety fixes, migration fixes, or release-process fixes after freeze.
- Require compatibility impact notes and rollback guidance for every accepted change.

### v2.8.x — v3.0 release candidates

- Produce one or more v3.0 release candidates with reproducible artifacts and signed evidence indexes.
- Rehearse upgrades from supported previous lines and rollbacks where rollback remains supported.
- Re-run snapshot/restore, replay, pruning, multi-node, multi-miner, and RPC boundary validation.
- Verify that any implemented smart-contract surfaces remain fail-closed and inactive under the v1.0.0 activation state.
- Publish final operator documentation and known limitations before v1.0.0.

### v1.0.0 — Long-lived functional core

- Ship only when the core is stable enough to run for years under documented operating assumptions.
- Preserve compatibility and migration expectations unless a documented safety issue requires otherwise.
- Maintain release evidence, upgrade policy, rollback policy, and storage lifecycle policy as first-class release artifacts.
- Do not activate smart-contract deployment or execution at v1.0.0 mainnet launch, even when implementation is complete.

### Post-v3.0 — Smart-contract activation

- Treat smart-contract activation as a separate protocol-upgrade decision, not as completion work for v1.0.0.
- Require explicit activation parameters and a deterministic activation mechanism.
- Require dedicated consensus/replay, security, migration/compatibility, RPC/operator, and recovery evidence.
- Require an explicit go/no-go decision before activation.
- Never infer activation from code presence, build inclusion, configuration defaults, or implementation readiness.

## v1.0.0 minimum gates

v1.0.0 must not ship unless all of the following are true:

- No unresolved Sev-1 consensus or sync incident remains open.
- A completed 30-day stable testnet burn-in exists with incident notes and final sign-off.
- Release artifacts are reproducible and documented.
- Upgrade and rollback policy is documented, including supported paths and explicit non-supported paths.
- Storage migration policy is documented, including schema/version handling and recovery expectations.
- Snapshot/restore evidence exists for supported operating paths.
- Multi-node and multi-miner evidence exists and is linked from release evidence.
- Public, operator, and development RPC boundaries are documented.
- Smart-contract execution is proven inactive and non-interfering under the v1.0.0 mainnet activation state.

The bounded smart-contract core implementation must be recorded `CONTRACT_IMPLEMENTATION_READY` (#1333) before the separate final **mainnet** GO, as required by [#781](https://github.com/AuriaLABS/PulseDAG/issues/781). It is not a prerequisite for public-testnet GO. Implementation readiness never authorizes deployment or execution.

## Guardrails

- Do not activate smart contracts in v1.0.0 mainnet. Implementation may be ready, but activation belongs to a later dedicated protocol upgrade.
- Do not allow smart-contract code presence or configuration alone to activate contract deployment, execution, or contract-specific state transitions.
- Do not add pool coordination logic inside `pulsedag-miner`.
- Keep the miner external and standalone.
- Do not claim full Kaspa/GHOSTDAG compatibility unless implemented, tested, and documented.
- v2.3.0 is a readiness decision, not an automatic public launch.
- v3.0 must prefer durability, migration safety, reproducibility, and operator evidence over feature expansion.

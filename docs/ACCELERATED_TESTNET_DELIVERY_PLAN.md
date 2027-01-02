# Accelerated internal testnet delivery plan

Recorded: 2026-12-27 (Europe/Madrid).

Status: owner-requested internal engineering plan, not release acceptance or public launch authorization.

## Authority and scope

The owner requested applying the accelerated schedule proposed in the project conversation. The planning decision is recorded in [execution board #1468](https://github.com/AuriaLABS/PulseDAG/issues/1468#issuecomment-8128502526).

- Internal public-testnet goal: **2027-03-10**.
- Retained official conditional planning baseline: **2027-03-31**; April contingency remains available if evidence slips.
- Potential acceleration: **21 calendar days**. This is a stretch goal, not a measured delivery forecast or a promise.
- Software release line: PulseDAG 1.0.0; initial network protocol: native-v3.
- This companion plan advances internal target dates only. The [canonical roadmap](ROADMAP_V1_0_0.md), its acceptance scope and [#781](https://github.com/AuriaLABS/PulseDAG/issues/781) remain authoritative for launch requirements. The existing roadmap dates remain the official conditional baseline until separately revised.

No requirement is marked complete by adopting this plan. No runtime, configuration, genesis, key, artifact, release, branch-protection or public activation changes are authorized by this document.

## Milestones

All target dates below are in 2027. Evidence requirements retain their existing scope; the summaries do not replace the complete acceptance checklists.

| Milestone | Accelerated internal target | Official planning baseline retained | Required evidence |
| --- | --- | --- | --- |
| Cryptographic and PoW foundations | January 5 | January 15 | Pinned hybrid dependencies; real Ed25519 AND ML-DSA-65 signing and verification; independent vectors and downgrade/cross-chain negatives; bounded codec and wallet/key-custody foundations; selected PulseHash reference, vectors and measured CPU evidence. Preserve PQ-02 through PQ-05 and POW-01 scope. |
| Native monetary authority and integration | January 25 | February 12 | Approved hybrid UTXO/reward admission and deterministic multiparent replay; atomic accepted-state writer and rollback; hybrid-only outputs; canonical PulseHash CPU miner/validator, work/retarget, RPC and authenticated identity integration. |
| Security and recovery | February 10 | February 26 | Hybrid checkpoint trust, resource/fee limits, benchmark and denial-of-service evidence, fuzzing and authenticated daemon recovery binding; applicable minimum offline safety and security checks. |
| Integrated candidate freeze | February 20 | March 12 | Exact node/CPU-miner/wallet candidate; required offline/CI hybrid recovery including isolation, prune/restart/rejoin and identical state/supply; source, network identity, configuration and artifact hashes bound to the candidate. |
| Testnet readiness / GO-NO-GO review | March 5 | March 26 | Every applicable pre-testnet gate in #781 evidenced on the exact candidate, including security, packaging, operator, incident, STOP/reset and rollback requirements. The review date does not itself grant GO. |
| Conditional public testnet | March 10 | March 31 | Execute only after the explicit GO_PUBLIC_TESTNET decision in #781 identifies the exact accepted candidate, artifacts, configuration, genesis/network identity and responsible operator. |

## Critical-path execution

Prioritize authenticated identity and the canonical single-PoW migration, production GD-08 and its atomic accepted-state writer, node/miner/wallet integration, and reachable security or recovery blockers. Necessary security work continues in parallel. Discretionary refactoring and CI consolidation must not displace launch-critical dependencies; required tests, review and evidence retention remain unchanged.

The first checkpoint is January 5. Treat it as a target requiring fresh validation of feasibility and evidence, not as confirmation that the foundations are already complete. The same rule applies to every later checkpoint.

Preserve the existing pre-testnet, post-testnet and mainnet division in #781. This plan neither requires a separately deployed private monetary network nor adds physical GPU acceptance as a testnet prerequisite. It does not move extended post-GO live experiments into pre-GO gates. It also does not waive applicable offline/CI requirements, wallet-secret safety or known reachable security and deterministic-consensus blockers.

## Reporting and re-estimation

At each project review, and whenever a critical dependency slips, record:

1. The milestone, accelerated internal target and retained official baseline separately.
2. Actual merged commits and exact tested SHAs, with links to named tests, logs, artifacts and review findings.
3. Whether the evidence concerns experimental/test-only code, integrated but inactive code, or the real accepted-state runtime.
4. Remaining dependencies and a revised forecast when justified. Change target dates rather than remove requirements.

Do not infer completion from PR counts, aggregate green workflow totals, earlier SHAs, documentation approvals or subjective progress percentages. No delivery-capacity or launch-probability estimate is established by this planning change.

## Launch decision and mainnet separation

[#781](https://github.com/AuriaLABS/PulseDAG/issues/781) remains the sole final public launch-authorization record. Missing or failed required evidence means NO-GO, including on March 10 and March 31. The retained March 31 baseline is not an automatic launch fallback.

This change does not register GO_PUBLIC_TESTNET, trigger conditional deployment, change the existing execution delegation, publish endpoints or authorize monetary mining. The recorded state remains TESTNET NO-GO / MAINNET NO-GO / monetary mining OFF / contracts INACTIVE.

No mainnet date is advanced or assigned here. Mainnet retains its separate GO and all existing requirements, including at least 30 meaningful consecutive public-testnet days and applicable exact-candidate security, resilience and production gates. The observation clock starts only after the authorized public testnet actually exists. PQ-12 remains under its existing owner-approved internal-review policy; this calendar change does not alter it.

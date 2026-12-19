# Public testnet checklist — T0 entry and T1 follow-up

PRE-GO as of 2026-12-17. All checkboxes below remain unchecked pending exact-candidate evidence. The [launch runbook](runbooks/V3_0_0_TESTNET_FIRST_LAUNCH.md) and [#781](https://github.com/AuriaLABS/PulseDAG/issues/781) control the decisions. There is no mandatory private live monetary rehearsal.

## T0 — before public testnet GO

- [ ] Freeze and implement native GD-01..08 monetary admission, selected PulseHash matrix v1.1/Q64/D=8 with no legacy fallback, hybrid authorization, deterministic fees/rewards and UTXO.
- [ ] Exact-candidate offline/CI tests for malformed inputs, invalid work/signatures, conflicting spends, supply invariants, atomic writes, recovery, P2P/RPC resource bounds and contracts INACTIVE.
- [ ] T0 PQ-01–08, PQ-10–11 evidence complete, including the required local/CI five-daemon native hybrid recovery.
- [ ] Frozen testnet-only identity, configuration, genesis, wallet/bootnodes, explicit activation guard, mainnet denial.
- [ ] Exact-source binary/package smoke, dependency/security review, safe operator/RPC configuration, backup/incident/reset policy and monitoring.
- [ ] Operator roles and procedures prepared per [operator entry checklist](checklists/PUBLIC_TESTNET_OPERATOR_ENTRY_CHECKLIST.md).
- [ ] Public disclaimer: test coins have no monetary value, may reset and never migrate to mainnet; contracts inactive.
- [ ] Explicit GO_PUBLIC_TESTNET for exact artifact and identity recorded in #781.

## T1 — only on authorized public testnet

- [ ] First accepted monetary block and signed hybrid transfer, fees/rewards and independent state reconciliation.
- [ ] Node/miner propagation across peers, sync, rejoin, bounded orphan/mempool, RPC and event observations.
- [ ] Execute the [five-node/four-miner 24-hour continuity drill](runbooks/FINAL_POW_PUBLIC_TESTNET_DRY_RUN.md) and preserve its [quantitative criteria](checklists/PUBLIC_TESTNET_READINESS_CRITERIA.md), perturbation and recovery evidence.
- [ ] Record all incidents, restore/prune/snapshot and re-test results with exact SHA and UTC.
- [ ] Collect at least 30 consecutive days of meaningful public-testnet operation, reset the period when evidence is invalidated.

## T1 recommended interim observation checkpoints

- [ ] Preserve the earlier three-node 24-hour basic-stability check (or stronger five-node continuity drill).
- [ ] Record 72-hour stability across three to five nodes and a seven-day continuous intermediate observation as recommended checkpoints; neither replaces the mandatory 30 meaningful consecutive public-testnet days.
- [ ] Record Windows/Linux binary distribution evidence for the approved release targets under T0/M0 package acceptance.

## Separate mainnet gate

A T1 pass or 30 days of operation never authorizes mainnet or contracts. Meet every M0 gate, including distinct mainnet identity, final production security and bounded contract core READY but INACTIVE; contracts stay INACTIVE throughout software release 1.0.0 using protocol v3. Separate GO_V3_MAINNET required.

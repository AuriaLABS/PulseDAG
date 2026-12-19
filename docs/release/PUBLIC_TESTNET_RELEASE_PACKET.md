# Public testnet release preparation packet

**DRAFT / NO-GO / NOT FOR ANNOUNCEMENT OR DEPLOYMENT.** Revision 2026-12-17. Target date 2027-03-31 is conditional engineering planning, not a promised launch. Authority: [#781](https://github.com/AuriaLABS/PulseDAG/issues/781). No external outreach before the authorized public launch. Use this packet only to prepare and record verified release evidence; it is not the signed evidence ledger.

## Freeze record — fill only from independently verified exact candidate

| Field | Verified value |
| --- | --- |
| Source SHA / tree SHA | PENDING |
| Exact release tag, asset manifests / signatures / hashes | PENDING |
| Proof profile | Owner-selected PulseHash matrix v1.1 / Q64 / D=8; canonical runtime and review pending |
| Authenticated proof/work/profile/config digests | PENDING (study pins not valid public identity) |
| GD-08 version, K, monetary policy and finality identity | PENDING integrated freeze |
| Testnet chain ID / genesis / signing domain | PENDING |
| Bootnode multiaddrs / peer identities | PENDING |
| Node/miner/wallet packages and validated OS targets | PENDING |
| Public explorer/read-only RPC, separate reviewed submission/miner interfaces | PENDING |
| Operator roles, monitoring, STOP/reset/upgrade/rollback procedures | PENDING |
| T0 evidence ledger and actual #781 GO link | PENDING |

## Pre-GO release tasks

- [ ] Obtain exact native consensus, economic, hybrid wallet, atomic storage and identity-bound activation evidence under T0.
- [ ] Resolve reachable security blockers, verify provenance/locked dependencies and public-surface bounds; capture residual risk and review evidence.
- [ ] Verify packages, signatures/checksums, supported targets, install and smoke tests.
- [ ] Confirm read-only public RPC vs separate reviewed transaction/miner interfaces; no secret custody/admin exposed.
- [ ] Fill exact operator startup, health, emergency stop, reset/recovery and escalation procedure with actual verified configuration and commands.
- [ ] Review final public documentation (whitepaper, participant guide, known limits); no unsupported performance, energy, ASIC, PQ-resistance, decentralization or GPU claims.
- [ ] Record explicit GO_PUBLIC_TESTNET in #781 and stage-specific [exact-candidate ledger](V3_EVIDENCE_LEDGER.md).

## Announcement draft — release only after authorization

**NOT APPROVED FOR PUBLICATION**

PulseDAG opens its first public native-v3 testnet after completion of the applicable launch checks. This experimental network is intended to validate the selected PulseHash proof, native DAG monetary consensus, node recovery and hybrid transaction authorization in real public operation.

Testnet coins have no monetary value. The network may reset, software may change, and testnet balances never migrate to mainnet. Smart-contract deployment and execution remain inactive. Use only the verified download, network identity and operating instructions in the official release record.

Before publication, replace this draft with the exact launch timestamp, release/download links, network identity, verified documentation, incident and support channels, known limitations and the #781 authorization link. Verify the first accepted monetary block before announcing that mining is live. Mainnet is not launched or promised by this announcement.

## Post-GO evidence and communications

Record UTC launch, first accepted block and signed transfer, daily monitored operation, reset/upgrade notices, incidents and remediation with exact candidate identity. Perform the T1 live continuity/recovery and adversarial evidence on testnet. Track the >=30-day meaningful observation window; a reset invalidating evidence restarts the period. Do not announce a mainnet date, release, exchange listing, investment return, or live contracts based on this packet. Mainnet requires a distinct production identity and independent GO.

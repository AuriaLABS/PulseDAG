# PulseDAG node operations

**PRE-GO preparation and operational requirements only.** PulseDAG 1.0.0 targets native-v3 as its initial and sole network protocol. The exact native candidate has not been frozen. Follow [launch control #781](https://github.com/AuriaLABS/PulseDAG/issues/781), [first-network launch](V1_0_0_TESTNET_FIRST_LAUNCH.md), and the [native operator quickstart](V3_OPERATOR_QUICKSTART.md). Do not use prototype deployment profiles, commands or keys.

## Purpose

Define the day-to-day safety contract for node, miner, monitoring, recovery and release operations. Concrete install/start/upgrade/restore commands must be bound to the exact approved native candidate in the [release preparation packet](../release/PUBLIC_TESTNET_RELEASE_PACKET.md).

## Scope and guardrails

- Testnet and mainnet require separate GO decisions. No private live network, prior balance migration or older network compatibility is required.
- Node admin and management RPC remain private; use a reviewed public-safe read-only RPC edge over TLS only after authorization. Mining is external to the node, with a separate approved endpoint.
- Contracts remain INACTIVE; monetary mining remains OFF until authorized. No operation authorizes publication or starts/backdates the 30-day public-testnet clock.
- Bind every action to the source SHA, artifact checksum, config/genesis/chain/signing identity and storage identity. Changes to runtime or packaging invalidate affected evidence. Preserve immutable evidence and run the relevant lifecycle, recovery, packaging, security and smoke checks.

## 1. Bootstrap a node host

Assign accountable operators, use least privilege and separate configuration, immutable release directories, state, persistent peer identity, logs and incident evidence. Verify owner-only identity permissions, time synchronization, DNS/TLS responsibility, capacity, unique storage and peer identities, release provenance and the approved preflight for the exact native candidate. Require exclusive lifecycle locks, PID identity checks and fail-closed startup. Before GO, prepare only; do not start a public node or use a prototype profile.

## 2. Attach the external miner

Only after applicable GO and approved node/miner identity. Require verified health, correct chain/genesis, accepted-state consistency, credible peer convergence and monitoring. Use a separate miner process with reviewed job identity, expiry, expected bits, hybrid reward address and durable admission verification. Keep miner logs separate; never include payout secrets or credentials. A valid solution is not monetary acceptance.

## 3. Routine health check

Use the approved candidate's read-only health/status, sync verification, P2P, mempool, PoW and monitoring interfaces; confirm all expected exporters collect successfully, peer counts and selected height are credible, state/replay integrity holds, and no critical alert is active. See [maintenance self-check](MAINTENANCE_SELF_CHECK.md) and [incident response](INCIDENT_RESPONSE.md).

## 4. Upgrade and rollback

Capture exact-candidate baseline and backups. Use immutable releases and atomic activation with a verified previous release and rollback plan. Fail closed if new binary, config or state identity is incompatible; recover through the reviewed procedure, never force a predecessor protocol or overwrite live storage. Check selected tip/order, state root, supply, sync, peers, monitoring and miner admission after the action. Retain the prior release until independent review closes the maintenance ticket.

## 5. Snapshot, prune, restore, and backup

- Verify snapshot authentication, native identity and replay/accepted-state equivalence before use; preserve the rollback floor and a verified pre-action backup.
- Never prune without a validated snapshot and approved retention policy; do not copy live RocksDB files manually. Back up identity material separately.
- [Snapshot restore](SNAPSHOT_RESTORE.md), [prune/restore drill](SNAPSHOT_PRUNE_RESTORE_DRILL.md) and [rebuild and replay](REBUILD_FROM_SNAPSHOT_AND_DELTA.md) retain transferable regression requirements. Their prototype commands are not native operator instructions; require independently verified native replacements before destructive maintenance.
- Record pre/post state, timing, coherence, fallback and evidence checksums for the exact candidate.

## 6. Partition, lag, and rejoin

Use [P2P recovery](P2P_RECOVERY.md) and [recovery orchestration](RECOVERY_ORCHESTRATION.md) as requirement references; confirm supported mechanisms on the candidate. Keep an independent recovery route, use scoped reversible isolation and bounded deadlines, avoid restarting all nodes simultaneously, and preserve evidence before and after the action.

## 7. Incident evidence

Create a separate redacted immutable evidence bundle for each affected node: source/config/artifact/identity, timeline, health, sync, peers, accepted-state observations, logs, manifests and SHA-256 checksums. The existing `scripts/private_testnet/collect_incident_evidence.py` is a transitional read-only collection helper; validate its endpoints/redaction against the native candidate before use. See [incident response](INCIDENT_RESPONSE.md).

## 8. Stop and decommission

Stop external mining/admission if needed, cleanly stop the node using the approved lifecycle procedure, preserve evidence and backups, revoke access, and preserve or destroy retired identity material according to the security decision. Never unintentionally reuse an identity.

## Exit criteria for an operator action

Health, state/supply integrity, sync, expected peers, monitoring and applicable external miner admission are independently verified; evidence is immutable and reviewed; no unresolved security/integrity issue or unsupported launch claim remains. An operational result is not a GO decision.

Historical prototype procedure: [immutable Git reference](https://github.com/AuriaLABS/PulseDAG/blob/c95b8fb7da720acb149dce24eb9ac90565df821f/docs/runbooks/V2_3_0_PRIVATE_TESTNET_OPERATIONS.md).

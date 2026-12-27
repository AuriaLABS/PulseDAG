# Native-v3 operator quickstart

**PRE-GO; no approved public endpoints, artifacts, configs or identity exist.** This is a staged operator guide, not runnable public deployment commands. Public testnet is the first actual native monetary network; mainnet requires its own separate GO.

## Stage A — safe preparation now

1. Read [launch control #781](https://github.com/AuriaLABS/PulseDAG/issues/781), the [launch sequence](V1_0_0_TESTNET_FIRST_LAUNCH.md) and [role/host preparation](V1_0_0_PUBLIC_TESTNET_PREP.md).
2. Assign accountable seed, node, read-only RPC, monitoring and miner operators. Record backup and incident owners, host roles, capacity, UTC synchronization and recovery procedures. Leave real endpoints and keys out of Git.
3. Verify approved release assets when available using [binary verification instructions](../INSTALL_BINARIES.md); verify checksum, provenance, source SHA, and exact artifact/manifest identity. A package smoke test is not a launch decision.
4. Validate the planned genesis, chain ID, signing domain, config digest, bootnodes and storage/key separation offline. Require the authenticated PulseHash matrix v1.1/Q64/D=8 profile and native hybrid GD-08 authority. Shape and byte-consistency checks in the [offline identity guide](V3_PUBLIC_TESTNET_IDENTITY_DRAFT_OFFLINE.md) are not authentication or GO.
5. Keep existing pre-GO public-testnet templates disabled. They use prototype modes and cannot start native v3 by flag changes. Never use study profile keys/genesis, KHeavyHash fallback or a persisted sidecar as activation permission.

## Stage B — only on exact GO_PUBLIC_TESTNET

Confirm the actual [release preparation packet](../release/PUBLIC_TESTNET_RELEASE_PACKET.md) is filled and independently checked against the exact #781 decision. Execute the candidate-specific commands recorded by launch operators, not hypothetical commands from this guide.

- Bring up the approved bootnodes with persistent peer identities, then approved ordinary nodes and monitor convergence. Use private admin/management only; expose a reviewed public-safe read-only RPC edge over TLS. Public-safe listeners do not accept transactions or mining submissions.
- Bring up the external CPU miner on a reviewed separate mining endpoint using a dedicated hybrid reward address. Verify issued identity, expected bits, job expiry and accepted block membership; a valid solution/share is not monetary acceptance.
- Use only the candidate's approved signed-transaction relay and local hybrid wallet tooling; never expose keys or admin endpoints.
- Record first accepted monetary block, UTC, chain/genesis, source/config/artifact digests, independent node state/UTXO observations and monitoring. Start T1 evidence no earlier than the first genuine authorized block.

## Stage C — validation, incidents and stop

Run the [T1 continuity drill](FINAL_POW_PUBLIC_TESTNET_DRY_RUN.md) and [quantitative criteria](../checklists/PUBLIC_TESTNET_READINESS_CRITERIA.md), record meaningful daily operation for >=30 consecutive days, signed transfers, fee/reward conservation, recovery, pruning, restarts and adversarial behavior. Record resets and evidence invalidation.

STOP and contain the affected service if chain identity, accepted-state root, supply, signature enforcement, contract inactivity, artifact provenance, isolation or durable consistency fails. Suspend affected mining/admission and exposure through the approved operator mechanisms. Preserve logs, exact source/config identifiers and durable evidence without keys or secrets. Do not overwrite storage, force a legacy fallback or relaunch on an incompatible backup. Escalate privately for security issues and record remediation/retest; resume only per the authorized procedure.

Mainnet remains separately NO-GO; the observation period never enables contracts. The full concrete service, command, port and reset matrix must be filled out against the eventual exact release, rather than invented today.

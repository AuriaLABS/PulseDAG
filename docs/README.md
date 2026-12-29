# PulseDAG documentation

Active development, CI, release evidence, and readiness work target **v1.0.0**. Native-v3 is the initial and sole supported network protocol; component schema versions do not imply additional network protocols.

`main` is the moving v1.0.0 construction line, not a frozen tag. The exact candidate is not yet frozen, and this state does not authorize a GitHub Release, public-testnet launch, mainnet launch, Day 0, default high-cadence activation, or smart contracts.

Current guardrails:

- candidate decision: `PENDING_EXACT_CANDIDATE_EVIDENCE`;
- `public_testnet_ready=false`;
- `thirty_day_public_testnet_clock_started=false`;
- `contracts_enabled=false`;
- active release/readiness CI must identify v1.0.0;
- PulseDAG has no previously deployed network; no legacy network compatibility is required.

## Start here

- [Technical whitepaper draft](WHITEPAPER_DRAFT.md) — architecture, economics, evidence and open decisions; not a released specification.
- [Developer guide](DEVELOPER_GUIDE_V3.md) — locked builds, focused offline checks and review handoff.
- [Native operator quickstart](runbooks/V3_OPERATOR_QUICKSTART.md) — staged preparation and post-GO procedure.
- [Native wallet guide](WALLET_GUIDE_V3.md) — hybrid authorization and custody boundaries.
- [Release preparation packet](release/PUBLIC_TESTNET_RELEASE_PACKET.md) — pending exact artifacts, identity and announcement; no GO.

## First-network authority

- [`FIRST_NETWORK_BASELINE.md`](FIRST_NETWORK_BASELINE.md)
- [`MONETARY_POLICY_V3_0_0.md`](MONETARY_POLICY_V3_0_0.md)
- [`runbooks/V1_0_0_TESTNET_FIRST_LAUNCH.md`](runbooks/V1_0_0_TESTNET_FIRST_LAUNCH.md)

## Current v1.0.0 authority

The owner-selected first-network PoW is PulseHash matrix v1.1 / Q64 / D=8. Integration includes gated header/frame verification and offline signed RocksDB recovery with ordinary-spend accounting and pre-maturity reserve checks (#1752, #1759, #1764, #1766, #1769, #1770). The owner [approved and authorized GD-08 as the monetary authority](MONETARY_POLICY_V3_0_0.md#gd-08-monetary-authority) on 19 December 2026. Activation is approved; production integration and exact-candidate network-bound evidence remain pending. See the roadmap status and PoW migration contract below. The first public testnet remains NO-GO.

- [`ROADMAP_V1_0_0.md`](ROADMAP_V1_0_0.md)
- [`ROADMAP_V1_0_LONG_LIVED_CORE.md`](ROADMAP_V1_0_LONG_LIVED_CORE.md)
- [`VERSION_MATRIX.md`](VERSION_MATRIX.md)
- [`BLOCK_HEADER_V2_CANONICALIZATION.md`](BLOCK_HEADER_V2_CANONICALIZATION.md)
- [`TRANSACTION_PROTOCOL_V2.md`](TRANSACTION_PROTOCOL_V2.md)
- [`PULSECLOCK_V1.md`](PULSECLOCK_V1.md)
- [`FINALITY_ENVELOPE_V1.md`](FINALITY_ENVELOPE_V1.md)

Transaction/header v2 documents remain protocol-component specifications inside the v3 candidate; they are not separate release targets.

## Operator documentation

- [`INSTALL_BINARIES.md`](INSTALL_BINARIES.md)

- [Runbook index](runbooks/INDEX.md)
- [`RUNBOOK.md`](RUNBOOK.md) — historical prototype command examples
- [`API_V1.md`](API_V1.md)
- [`PUBLIC_SAFE_RPC.md`](PUBLIC_SAFE_RPC.md)
- [`POW_PULSEHASH_SELECTION_REVIEW.md`](POW_PULSEHASH_SELECTION_REVIEW.md) — selected profile, exact evidence and accepted-state contract
- [`NATIVE_POW_REPLACEMENT_PLAN.md`](NATIVE_POW_REPLACEMENT_PLAN.md) — canonical migration plan
- [`POW_SPEC_FINAL.md`](POW_SPEC_FINAL.md) — historical v2.2.10 specification, not first-network authority
- [`POW_CURRENT_PATH.md`](POW_CURRENT_PATH.md) — historical v2.4.0 audit guide, not current operator instructions

## Evidence and launch gates

- [`RELEASE_EVIDENCE.md`](RELEASE_EVIDENCE.md)
- [`BURN_IN_GATE.md`](BURN_IN_GATE.md)
- [`checklists/PUBLIC_TESTNET_OPERATOR_ENTRY_CHECKLIST.md`](checklists/PUBLIC_TESTNET_OPERATOR_ENTRY_CHECKLIST.md)

Earlier development evidence may be retained for applicable regression and provenance, not network compatibility. It does not satisfy a v1.0.0 launch gate unless the corresponding workflow reruns it against the exact v1.0.0 candidate SHA.

## v1.0.0 product and native-v3 protocol work

- [`ACCESS_SET_V1.md`](ACCESS_SET_V1.md)
- [`COVENANT_VAULT_V1.md`](COVENANT_VAULT_V1.md)
- [`COVENANT_HTLC_V1.md`](COVENANT_HTLC_V1.md)
- [`COVENANT_PAY_STREAM_V1.md`](COVENANT_PAY_STREAM_V1.md)
- [`COVENANT_MULTISIG_V1.md`](COVENANT_MULTISIG_V1.md)
- [`COVENANT_CHANNEL_V1.md`](COVENANT_CHANNEL_V1.md)
- [`COVENANT_COLORED_UTXO_V1.md`](COVENANT_COLORED_UTXO_V1.md)
- [`BASED_APPS_V0.md`](BASED_APPS_V0.md)
- [`PULSEDAG_VERIFY_V1.md`](PULSEDAG_VERIFY_V1.md)
- [`WORK_CERTIFICATE_V1.md`](WORK_CERTIFICATE_V1.md)
- [`USER_SURFACE_V1.md`](USER_SURFACE_V1.md)

These surfaces remain independently gated. The native-v3 protocol identity does not by itself enable contracts, covenants, high cadence, GPU production claims, or any other disabled feature.

## Maintenance and history

- [`REPOSITORY_STANDARDS.md`](REPOSITORY_STANDARDS.md)
- [`archive/README.md`](archive/README.md)

Historical development evidence is not active operator guidance. Preserve applicable regression evidence and Git provenance; remove obsolete instructions from the active tree after reference review.

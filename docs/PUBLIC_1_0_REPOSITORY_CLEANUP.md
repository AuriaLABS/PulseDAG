# Public 1.0 repository cleanup

Status: **AUDIT COMPLETE — CLEANUP IN PROGRESS**

This document tracks the repository work required to prepare PulseDAG for its first public software release, **PulseDAG 1.0**. PulseDAG protocol **v3 is the initial and only protocol version for the first network**. Protocol v1 and v2 compatibility must not be supported or advertised. A `v1` or `v2` label may remain only for a distinct component-level format inside protocol v3, after its use is verified; it must not imply support for an older network protocol.

## Baseline inspected

Audit target: `main` at commit `49d3073cdc3cd3ad9b165909eddc03487aebefa1` (19 December 2026).

- 1,095 tracked files.
- 111 GitHub Actions workflows.
- `crates/pulsedag-p2p/src/lib.rs`: about 719 KB in one file.
- `apps/pulsedagd/src/main.rs`: about 665 KB in one file.
- Other large production files include `pulsedag-storage/src/lib.rs` (about 187 KB), `pulsedag-rpc/src/handlers/runtime.rs` (about 150 KB), and `pulsedag-miner/src/main.rs` (about 106 KB).
- The repository contains retained v2.3-era workflows and runbooks, many task-numbered workflows and fixtures, active v3 protocol implementation files, curated evidence, and historical/prototype material. Names alone do not establish that a file is safe to remove.

The existing workspace is already split into application and crate directories. The cleanup should preserve that ownership model while breaking oversized modules into cohesive, reviewable files.

## Preliminary single-protocol audit

The first code-search pass found these prior-network compatibility surfaces. They are removal candidates for the v3-only first network, subject to a call-site/dependency check before deletion:

| Area | Paths or symbols found | Required disposition |
|---|---|---|
| Transaction protocol | `docs/TRANSACTION_PROTOCOL_V2.md`, `TRANSACTION_VERSION_V1`, legacy validation/admission paths in `crates/pulsedag-core/src/tx_protocol.rs` and related RPC code | Remove prior-network v1/v2 admission and negotiation. Keep only transaction formats explicitly required by the initial v3 protocol. |
| Consensus and genesis | `genesis_v2.rs`, `header_v2.rs`, `mining_v2.rs`, `pow_v2.rs`, `network_block_v2.rs`, `state_replay_v2.rs`, and legacy branches in `pow_protocol.rs` | Map production call sites; remove old network consensus/genesis paths once v3-only startup and replay are confirmed. |
| Activation and storage | `protocol_startup_v2.rs`, `protocol_runtime_v2.rs`, and activated-v2 runtime records | Remove alternate protocol activation and restoration paths. Preserve only storage encoding versions required to read/write the v3 chain's own data. |
| Wallet and P2P | `crates/pulsedag-wallet/src/protocol_v2.rs`, `crates/pulsedag-p2p/src/messages/protocol_v2.rs`, and versioned capability/handshake paths | Remove network negotiation/fallback for older protocols; keep v3-only peer identity and message admission. |
| Component formats | v1/v2-labelled headers, transactions, RPC messages, and codecs imported by native-v3 modules | Inspect individually. A component schema number is not automatically a separate network protocol; retain it only when the v3 specification and active consumers require it. |

This is a search-based inventory, not a proof that any one file is unreachable. The next code change must trace callers from node startup, RPC, wallet, miner, P2P, persistence, and replay before deleting a prior-network path. Add or retain tests that establish protocol-v3-only rejection and v3 behavior. Do not retain a protocol-v1/v2 compatibility suite as a reason to keep old production admission.

### Active implementation mismatch found

The source audit shows the current production path is not yet a v3-only initial protocol:

- `crates/pulsedag-core/src/protocol.rs` defines legacy v1 and activated v2 identities. Its v3 header number is explicitly reserved, while `ProtocolActivationIdentity::activated_v2` binds v2 transaction/header formats to `ghostdag_v1`.
- `apps/pulsedagd/src/startup_protocol.rs` defaults to `Legacy` and exposes `ghostdag_v1` selection.
- `apps/pulsedagd/src/main.rs` restores the activated-v2 runtime on startup.
- `crates/pulsedag-storage/src/protocol_startup_v2.rs` contains both the v2 startup path and a v3 monetary-runtime path that still uses `ProtocolActivationIdentity` and `ActivatedV2P2pRuntime`.

These are architectural blockers for the requested initial protocol v3. Do not mark the software 1.0 candidate ready by changing version strings alone. First define the canonical v3 identity/genesis and move startup, accepted-state, P2P capabilities, wallet authorization, miner verification, persistence, and replay onto that identity. Then remove v1/v2 network selection and fallback in focused changes. Keep the chain in NO-GO until the exact v3 candidate passes its independent readiness gates.

The deeper genesis/runtime pass found additional coupling that must be resolved before deleting v2 support:

- `genesis_v3::init_chain_state_v3` currently creates a block with header version 2 and leaves the chain consensus mode as `Legacy`.
- The separate zero-allocation nanosecond v3 genesis envelope is explicitly described as dormant and is not the genesis used by that initializer.
- `network_runtime_v3.rs` drives `ActivatedV2P2pRuntime`; `mined_block_v3.rs` uses activated-v2 metadata, templates, header hashing, and transaction version 2.
- The configured single-node profile still requires `ghostdag_v1` and the v3.0.0-era chain/network identifiers.

Before editing consensus code, freeze a single initial-v3 protocol contract covering genesis bytes/hash and timestamp units, header and PoW domain, transaction/signature format, DAG ordering and monetary state, P2P capabilities, storage/replay identity, and wallet/miner behavior. Then migrate each consumer against that contract. Until the v3 genesis is the actual production startup path, earlier protocol removal would leave no valid network to launch.




## Implementation slices in review

All work below is in draft pull requests and remains unmerged. The following is an observed GitHub Actions snapshot on 20 December 2026, counting pull-request workflows only (not additional dynamic checks); no local test runs were performed during this cleanup pass.

| PR | Scope | State |
|---|---|---|
| [#1817](https://github.com/AuriaLABS/PulseDAG/pull/1817) | Canonical consolidated software 1.0.0 candidate (113 files); release paths/locks/modes, observability and guardrails; retains protocol-sensitive identifiers. | Draft; `f0044fc746a8`; 0/71 PR workflows passed, 0 failed, 71 pending. |
| [#1818](https://github.com/AuriaLABS/PulseDAG/pull/1818) | Alternative release proposal (56 files), reconciled into #1817; reference only, no separate merge. Close after consolidated CI verification. | Draft; `796420ed53a8`; 58/65 PR workflows passed, 7 failed, 0 pending. |
| [#1819](https://github.com/AuriaLABS/PulseDAG/pull/1819) | Extract daemon test modules from `apps/pulsedagd/src/main.rs`. | Draft; `3ef2254c880c`; 24/25 PR workflows passed, 0 failed, 1 pending. |
| [#1820](https://github.com/AuriaLABS/PulseDAG/pull/1820) | Extract P2P tests and move memory runtime/status models into focused modules. | Draft; `33f81b0d09b0`; 1/26 PR workflows passed, 0 failed, 25 pending. |
| [#1821](https://github.com/AuriaLABS/PulseDAG/pull/1821) | Extract storage tests from the main storage module. | Draft; `f46b221c2ffe`; 17/17 PR workflows passed, 0 failed, 0 pending. |
| [#1822](https://github.com/AuriaLABS/PulseDAG/pull/1822) | Extract miner tests from the CLI entrypoint. | Draft; `f6e67273f811`; 16/20 PR workflows passed, 0 failed, 4 pending. |
| [#1823](https://github.com/AuriaLABS/PulseDAG/pull/1823) | Extract RPC runtime tests and move event/SSE handlers into a focused module; correct CI-reported import order. | Draft; `ebb073d199d7`; 0/16 PR workflows passed, 0 failed, 16 pending. |

These are separate review units, not evidence that the v3-only migration is complete. The startup/genesis/consensus/P2P/wallet/miner/storage/replay blockers above still need implementation against one frozen protocol-v3 contract.

## Cleanup rules

1. Preserve the current `main` history. Do not rewrite or force-push the repository to make it look newly created.
2. Keep the public release version at 1.0.0 (`1.0` in user-facing release text) and keep protocol v3 as the sole initial network protocol. Remove protocol v1/v2 negotiation, admission, fallback, migration, and release claims. Preserve component-level format numbers only when they are required within v3 and cannot be mistaken for supported protocol versions.
3. Do not delete consensus, cryptographic, monetary, network, or recovery tests because they are old or have task-numbered names. First map every test to a current invariant and remove only proven duplicates, obsolete prototypes, or unsupported generated artifacts.
4. Keep release-readiness evidence distinct from regression coverage. A historical fixture may support regression testing but must not be presented as evidence that the exact 1.0 candidate is launch-ready.
5. Extract modules without changing behavior. Each extraction should have a narrow diff, compile/test evidence, and a rollback path before the next subsystem starts.
6. Consolidate workflows only after mapping their triggers, jobs, permissions, secrets, artifacts, and branch protections. Preserve required gates and evidence collection.
7. Keep retired material in Git history. Retain a short provenance note only when active documentation needs to explain a historical decision.

## Work sequence

### 1. Release identity and public entry points

- Make `VERSION`, the Cargo workspace, README, version matrix, security policy, roadmap, release workflows, observability paths, and the version-surface audit agree on PulseDAG 1.0.
- Search every active `v3.0.0`, protocol v1, and protocol v2 claim. Reconcile product release identity to 1.0 and make v3 the only supported network protocol; retain v1/v2 labels only for verified component-level formats or historical records, not as protocol compatibility.
- Keep the 1.0 product release and initial v3 protocol separate from testnet/mainnet GO decisions. A release number or protocol selection does not authorize network launch or activate disabled features.

### 2. Production module boundaries

Extract behavior-preserving modules, one subsystem at a time. Initial candidates, ordered by dependency impact:

1. P2P transport and peer/runtime concerns from `pulsedag-p2p/src/lib.rs`.
2. Daemon startup, configuration, node lifecycle, and RPC wiring from `apps/pulsedagd/src/main.rs`.
3. Storage API, accepted-state, replay, and snapshot responsibilities.
4. RPC handlers by public API area.
5. Miner CLI, work acquisition, verification, and device backends.

For each extraction, record the old/new public surface and confirm the single v3 protocol and persistence behavior did not change.

### 3. Tests, fixtures, and historical material

- Build a manifest with each test and fixture classified as active v3 invariant coverage, component-format regression, benchmark, fuzz input, launch evidence, prototype, duplicate, or generated output. Identify tests that still admit, negotiate, or replay a prior network protocol.
- Remove unsupported prior-protocol implementations and compatibility paths after confirming they have no required v3 component-format use. Remove other items only with a documented disposition and no active references.
- Move current tests next to their owning crate/application where practical; keep script tests and reusable helpers under `scripts/tests/`.
- Preserve independent cryptographic vectors, consensus edge cases, crash/restart tests, and adversarial P2P coverage.

### 4. CI and workflow consolidation

- Inventory all 111 workflows and map each to current code, owner, trigger, required status, and evidence output.
- Combine redundant execution paths by subsystem while keeping independent failure visibility and exact-candidate release gates.
- Remove workflows only after their coverage has a replacement and the replacement's checks have passed.

### 5. Public repository finish

- Keep active docs, commands, examples, and release artifacts aligned with PulseDAG 1.0.
- Remove stale instructions and unsupported scripts after link/reference scans.
- Review licensing, secret hygiene, reproducible builds, installation instructions, release artifacts, and release notes.
- Reconcile the final candidate and launch decision independently; repository cleanup alone cannot change NO-GO status.

## Completion gates

- One canonical 1.0 product-version source and no conflicting active release claims.
- Protocol v3 is the sole initial network protocol; no v1/v2 protocol negotiation, admission, fallback, or migration remains.
- Application and library entrypoints are small enough to navigate; responsibilities have explicit module owners.
- Every retained test, fixture, workflow, and evidence file has an identified purpose.
- No active documentation points to removed scripts or stale paths.
- Required CI, release-evidence, security, and readiness gates are preserved and bound to the exact candidate.
- Testnet remains NO-GO until its separate readiness authority grants GO; mainnet requires its own decision.

## Structural changes prepared

These are isolated draft pull requests based on the audited `main` commit. Tests were moved intact and none were removed.

| Area | Draft PR | File-size change |
|---|---:|---:|
| Daemon entrypoint tests | [#1819](https://github.com/AuriaLABS/PulseDAG/pull/1819) | `main.rs`: 665 KB → 564 KB |
| P2P runtime and tests | [#1820](https://github.com/AuriaLABS/PulseDAG/pull/1820) | `lib.rs`: 719 KB → 346 KB; separates P2P status, `MemoryP2pHandle`, and 12 test modules |
| Storage tests | [#1821](https://github.com/AuriaLABS/PulseDAG/pull/1821) | `lib.rs`: 187 KB → 99 KB |
| Miner entrypoint tests | [#1822](https://github.com/AuriaLABS/PulseDAG/pull/1822) | `main.rs`: 106 KB → 61 KB |
| RPC runtime events and tests | [#1823](https://github.com/AuriaLABS/PulseDAG/pull/1823) | `runtime.rs`: 150 KB → 78 KB |

The product-version update is consolidated in [#1817](https://github.com/AuriaLABS/PulseDAG/pull/1817); the alternative #1818 remains a reference, not a second integration candidate. The earlier #1817 P2P run passed all 572 library tests but failed repository hygiene on a stale roadmap marker. The consolidated head corrects that marker in the audit and hardening guards. The storage extraction passed all 17 observed PR workflows; the release, daemon, P2P, miner and RPC candidates have pending checks. All remain unmerged.

## Current execution status

- [x] Audit the initial network protocol paths and record the v3 startup/genesis/runtime blockers.
- [x] Prepare and consolidate the software 1.0.0 identity patch in #1817 (supersedes #1818; CI pending).
- [x] Prepare first behavior-preserving source extractions across daemon, P2P, storage, miner, and RPC.
- [ ] Review and validate the draft changes before merging.
- [ ] Migrate production startup, consensus, P2P, wallet, miner, persistence, and replay to the single initial v3 protocol.
- [ ] Classify and retire obsolete protocol implementations, tests, workflows, scripts, and documentation.
- [ ] Consolidate CI workflows while retaining required coverage.
- [ ] Re-run exact-candidate readiness checks after implementation.

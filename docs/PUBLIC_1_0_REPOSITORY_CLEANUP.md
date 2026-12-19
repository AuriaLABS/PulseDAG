# Public 1.0 repository cleanup

Status: **AUDIT COMPLETE — CLEANUP IN PROGRESS**

This document tracks the repository work required to prepare PulseDAG for its first public software release, **PulseDAG 1.0**. The requested release identity is 1.0; references such as `v3` in protocol types, wire formats, or consensus records are technical identifiers and must be retained when they describe actual protocol compatibility.

## Baseline inspected

Audit target: `main` at commit `49d3073cdc3cd3ad9b165909eddc03487aebefa1` (19 December 2026).

- 1,095 tracked files.
- 111 GitHub Actions workflows.
- `crates/pulsedag-p2p/src/lib.rs`: about 719 KB in one file.
- `apps/pulsedagd/src/main.rs`: about 665 KB in one file.
- Other large production files include `pulsedag-storage/src/lib.rs` (about 187 KB), `pulsedag-rpc/src/handlers/runtime.rs` (about 150 KB), and `pulsedag-miner/src/main.rs` (about 106 KB).
- The repository contains retained v2.3-era workflows and runbooks, many task-numbered workflows and fixtures, active v3 protocol implementation files, curated evidence, and historical/prototype material. Names alone do not establish that a file is safe to remove.

The existing workspace is already split into application and crate directories. The cleanup should preserve that ownership model while breaking oversized modules into cohesive, reviewable files.

## Cleanup rules

1. Preserve the current `main` history. Do not rewrite or force-push the repository to make it look newly created.
2. Keep the public release version at 1.0.0 (`1.0` in user-facing release text). Keep a protocol version label only where code or an authoritative specification requires it.
3. Do not delete consensus, cryptographic, monetary, network, or recovery tests because they are old or have task-numbered names. First map every test to a current invariant and remove only proven duplicates, obsolete prototypes, or unsupported generated artifacts.
4. Keep release-readiness evidence distinct from regression coverage. A historical fixture may support regression testing but must not be presented as evidence that the exact 1.0 candidate is launch-ready.
5. Extract modules without changing behavior. Each extraction should have a narrow diff, compile/test evidence, and a rollback path before the next subsystem starts.
6. Consolidate workflows only after mapping their triggers, jobs, permissions, secrets, artifacts, and branch protections. Preserve required gates and evidence collection.
7. Keep retired material in Git history. Retain a short provenance note only when active documentation needs to explain a historical decision.

## Work sequence

### 1. Release identity and public entry points

- Make `VERSION`, the Cargo workspace, README, version matrix, security policy, roadmap, release workflows, observability paths, and the version-surface audit agree on PulseDAG 1.0.
- Search for every active `v3.0.0` release claim and classify it as a product version, protocol identifier, historical record, or stale release configuration before changing it.
- Keep the 1.0 release target separate from testnet/mainnet GO decisions. A release number does not authorize network launch or activate disabled features.

### 2. Production module boundaries

Extract behavior-preserving modules, one subsystem at a time. Initial candidates, ordered by dependency impact:

1. P2P transport and peer/runtime concerns from `pulsedag-p2p/src/lib.rs`.
2. Daemon startup, configuration, node lifecycle, and RPC wiring from `apps/pulsedagd/src/main.rs`.
3. Storage API, accepted-state, replay, and snapshot responsibilities.
4. RPC handlers by public API area.
5. Miner CLI, work acquisition, verification, and device backends.

For each extraction, record the old/new public surface and confirm no protocol or persistence behavior changed.

### 3. Tests, fixtures, and historical material

- Build a manifest with each test and fixture classified as active invariant coverage, compatibility regression, benchmark, fuzz input, launch evidence, prototype, duplicate, or generated output.
- Remove only items with a documented disposition and no active references.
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
- Application and library entrypoints are small enough to navigate; responsibilities have explicit module owners.
- Every retained test, fixture, workflow, and evidence file has an identified purpose.
- No active documentation points to removed scripts or stale paths.
- Required CI, release-evidence, security, and readiness gates are preserved and bound to the exact candidate.
- Testnet remains NO-GO until its separate readiness authority grants GO; mainnet requires its own decision.

## Current execution status

- [x] Inventory main branch and identify top-level structure and large modules.
- [x] Record initial workflow and file-count baseline.
- [ ] Correct the product release version surfaces to 1.0.
- [ ] Extract large modules in focused changes.
- [ ] Classify tests, fixtures, scripts, documentation, and workflows before removals.
- [ ] Re-run repository hygiene and exact-candidate release gates after implementation.

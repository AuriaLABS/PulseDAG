# Public release 1.0.0 — repository cleanup plan

**Owner target:** public software release 1.0.0, tagged v1.0.0. This supersedes the active repository's v3.0.0 software-version target. It does not by itself authorize a release, testnet launch, or consensus activation.

**Protocol decision:** v3 is the sole initial public wire/network protocol. The 1.0.0 software release must not expose v1/v2 network compatibility, fallback, or a second protocol mode. This is a protocol scope decision, not a renaming exercise. Software semver remains 1.0.0; the sole protocol remains v3.

**Current cutover blocker on main (49d3073):** the daemon startup selector still supports Legacy and GhostdagV1, defaults to Legacy, and rejects monetary_v3. The external miner selects LegacyV1 or ActivatedV2 PoW paths and has no production native-v3 PulseHash path. Core still declares block-header versions V1/V2/V3 and transaction versions V1/V2; documentation currently treats some v2 component formats as part of the v3 candidate. Audit whether each is a separately selectable/negotiated protocol or only an internal encoding used inside v3. The public node/miner must expose and accept only protocol v3; any retained component encoding must be explicitly subordinate to v3 and cannot select a v1/v2 network path. Map each consumer and format before removing it. First deliver the complete, identity-bound v3 path through daemon, miner, wallet, P2P, RPC and storage; then remove v1/v2 runtime compatibility and revise the active protocol specs. Preserve historical vectors only as offline regression evidence where they protect a documented v3 invariant; they must never be selectable by a public node or miner. Until the v3 path is integrated, do not delete the old paths from main because that would leave no working first-network protocol.

## Current repository inventory

Snapshot: main at 49d3073cdc3cd3ad9b165909eddc03487aebefa1, using the recursive Git tree. These are counts of tracked paths, not a deletion list.

| Area | Count | Initial reading |
| --- | ---: | --- |
| All tracked files | 1,095 | Repository is large but substantially structured already. |
| GitHub workflow files | 111 | Keep every distinct security, build and acceptance guarantee. Consolidate only after matching the named tests and conditions. |
| docs/ files | 198 | Separate current operator/developer guidance from release history and research records. |
| scripts/ files | 203 | Inventory references and ownership before moving or removing helpers. |
| crates/ files | 455 | Nine workspace crates are already separated by major responsibility. |
| apps/ files | 63 | Daemon and standalone miner have distinct roles. |
| Test/fixture path matches | 225 | Broad path heuristic; each result still needs classification. |
| Paths containing v2_2_ | 27 | Historical naming is a review signal, not proof that its regression coverage is obsolete. |

The repository already has cleanup standards, a cleanup-candidate scanner, a strict hygiene checker and a version-surface audit. The active version is still pinned to v3.0.0 by VERSION, Cargo.toml, README, VERSION_MATRIX and the version audit. The audit explicitly fails any other release version. A partial text replacement would leave the repository inconsistent. A repository code search finds 81 files containing the literal v3.0.0 and 30 files with explicit preflight/control checks for it, spanning release docs, workflows, scripts, configs and runtime diagnostics. Those hits require classification: a literal 3.0.0 can also be an unrelated dependency version or protocol label, so do not global-replace it.

The active cleanup guidance says to classify historical material first, preserve relevant regression tests, keep supported behavior documented, and remove temporary/generated material. Follow that policy for the 1.0.0 transition.

## Cleanup rules

1. **Keep production paths and safety invariants.** Consensus, cryptography, wallet authorization, storage/recovery, P2P admission, RPC, and CPU mining tests stay until each invariant has an identified replacement test on the intended release line.
2. **Classify each test before removal.** Mark it as active release regression, protocol oracle/vector, historical provenance, duplicate coverage, prototype-only, or obsolete/unreferenced. A test is removable only after searching code, scripts, workflows and docs for its fixture/selector and documenting replacement coverage or why no replacement is needed.
3. **Keep historical evidence auditable.** Prefer immutable Git history with a short provenance index over copying old release bundles into active docs. Do not delete a unique security or consensus vector just because its file name contains an old version.
4. **Modularize by responsibility, without a behavior rewrite.** Split only modules whose measured size or mixed responsibilities make changes risky. Preserve public APIs and consensus bytes; use one focused refactor PR per subsystem, with exact behavior comparisons.
5. **Consolidate workflows by tested subsystem.** Preserve every distinct named test, architecture, fail-closed wrapper, security scan, path trigger and report. A workflow-count reduction is not success if it weakens trigger coverage or silently skips tests.
6. **Keep the default build and contributor path small.** Separate supported product code and developer commands from studies, historical oracle code and one-off experiments. Make study-only features explicit and ensure they cannot activate a public path.
7. **No release claims from cleanup alone.** A clean tree and version 1.0.0 do not establish readiness. Exact-candidate CI, artifact provenance, testnet identity, operational evidence and the separate #781 GO remain required.

## First measured modularization targets

Line counts and byte sizes below come from the tracked files at main 49d3073. They are refactor candidates, not approved deletions; production behavior and test coverage must stay identical.

| File | Size | What the source shows | Safe first step |
| --- | ---: | --- | --- |
| crates/pulsedag-p2p/src/lib.rs | 17,507 lines / 718,894 bytes | Several P2P responsibilities already have child modules, but the root file still owns extensive peer accounting, runtime and multiple inline test sections. | Continue extracting one cohesive production responsibility per PR; keep the existing P2P APIs and protocol-v3-only target explicit. Do not move all tests as one block because test modules are interleaved with production code. |
| apps/pulsedagd/src/main.rs | 12,791 lines / 664,742 bytes | The file already declares feature modules, yet startup/orchestration and a large inline test module remain together. The final unit-test module begins at line 10,409. | First move the final #[cfg(test)] module to a sibling tests.rs child module without changing its test bodies; then extract lifecycle/orchestration by responsibility. |
| crates/pulsedag-storage/src/lib.rs | 4,756 lines / 187,047 bytes | Storage, snapshots, prune/recovery, reports and a large inline test module share the crate root. | Separate tests and then split storage concerns while preserving database schema, keys and replay semantics. |
| crates/pulsedag-core/src/native_gd08_linear_monetary_trial_v3.rs | 5,293 lines / 199,849 bytes | File-level docs label it dormant, trial-only, linear-only and without production caller/writer/network activation. | Verify exported references; then isolate it as offline study/test support so trial APIs are not part of the production surface. Preserve useful vectors as regression evidence. |

The line-count audit is based on the exact retrieved source at the recorded commit, not a local execution of the cleanup scanner. It is a starting map only.

## Work sequence

### 1. Freeze the 1.0.0 version surface

Prepare one atomic version-surface change for VERSION, Cargo workspace/package metadata, README and docs indexes, VERSION_MATRIX, release/readiness validators, artifact names, CLI metadata and relevant workflows. Preserve internal protocol identifiers such as native-v3 where those identify wire or consensus formats. Update the version audit in the same change so it checks the intended split. Do not create a tag or GitHub Release.

### 2. Produce an evidence-based file map

Run the repository's cleanup inventory and strict hygiene checks from a clean checkout. For each candidate path record: reason, references found, current workflow/test consumers, category, proposed action, and replacement evidence. Add a module-size and responsibility report for apps/crates, plus duplicate-test and fixture-use maps. Keep the report tied to the exact main SHA.

### 3. Refactor source modules in small slices

Start with the modules shown by the line-count/responsibility report, not a blanket file move. For each slice: split parsing, orchestration, state, networking or policy into named modules; keep wire formats, public API and consensus results byte-identical; retain architecture coverage and replay vectors.

### 4. Prune and organize tests/fixtures

Move study-only tests behind explicit feature gates or into a clearly named study/test-support area. Remove obsolete or exact duplicate fixtures only after proving no workflow or production regression consumes them. Retain minimal canonical vectors for every supported protocol and security invariant.

### 5. Reduce CI duplication without coverage loss

Group equivalent jobs by subsystem and target matrix. Before removing a workflow, capture its triggers, named tests, architecture, strictness and artifacts in a coverage map. Confirm each item executes exactly once or intentionally in multiple contexts after consolidation.

### 6. Publish the release-facing repository

Make the root README a short 1.0.0 product entry point. Keep contributor, operator, wallet, mining and security guides current and linked. Move obsolete procedures out of the active guidance only after checking every command and reference. Retain an explicit statement of supported versus experimental features and current launch authorization.

## Completion evidence

The cleanup is ready for release review only when:

- all active software-version surfaces consistently identify 1.0.0 while protocol IDs are accurately labeled separately;
- the cleanup classification accounts for every proposed deletion/move and no unique required test is lost;
- modularization PRs preserve exact protocol behavior and their required CI;
- workflow consolidation preserves all previous required named tests, triggers, architectures and security checks;
- strict repository hygiene and exact-candidate build, test and security evidence pass on the same recorded SHA;
- release artifacts and provenance are reproducible and the testnet identity is bound to the exact candidate;
- #781 records the separate public-testnet GO before any public launch.

**Current status:** audit snapshot prepared; no source, test, workflow or version files removed or changed in this plan. No 1.0.0 tag exists or is authorized.

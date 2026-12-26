# CI consolidation inventory — ENG-03 (#1623)

The [2026-12-18 baseline](https://github.com/AuriaLABS/PulseDAG/tree/91b7e930379c0938a201b0baa29873caedb4e0e9/.github/workflows)
contains 160 workflow files and 188 job definitions. The first GetBlock and
Task39 migration grouped 26 files into three in [#1773](https://github.com/AuriaLABS/PulseDAG/pull/1773).
The table below records that historical proposal. It predates the GPU merges and
the separately added hybrid-domain check.

[Native GetBlock follow-up #1799](https://github.com/AuriaLABS/PulseDAG/pull/1799)
merged as [5c87d00](https://github.com/AuriaLABS/PulseDAG/commit/5c87d001a7f2ea7b7892a22500571f6f2a39c3b2)
with 116 tracked workflows and 160 job definitions before matrix expansion.
[PoW oracle consolidation #1802](https://github.com/AuriaLABS/PulseDAG/pull/1802)
merged as [b108927](https://github.com/AuriaLABS/PulseDAG/commit/b1089271f1bfd8509c5bf35f99a43c873a57a389)
with 114 workflow files and 158 job definitions. The DAG-oracle follow-up
below projects 111 workflows and 155 job definitions.
Six workflows still match every PR into `main`. All three scheduled and five
reusable definitions are unchanged. Actual runs depend on changed paths,
repository settings and the event.

| Primary subsystem | Baseline | Proposed |
| --- | ---: | ---: |
| Security / release / operations | 18 | 18 |
| Quality / build | 6 | 6 |
| Consensus / monetary / crypto / mining | 78 | 76 |
| Network / recovery | 46 | 26 |
| Wallet / API | 2 | 2 |
| Storage / checkpoints | 10 | 9 |
| **Total** | **160** | **137** |

Count each workflow once. The Task39 replay group includes the independent storage job.
The 84 push, three scheduled and five reusable workflow definitions are unchanged.
Prefer adding checks to the matching subsystem when the triggers, permissions and
runner requirements agree. Keep independently privileged or scheduled work separate.

## Review before merging

- Verify old and new results on the same candidate, including deliberate failures,
  unrelated paths, cancellations and the contents and retention of evidence archives.
- Check effective required checks, queue rules and external dispatch callers against
  the mapping below. The visible branch summary lists no required status contexts.
  The active ruleset covers deletion, non-fast-forward pushes and Copilot review.
  The administrative protection endpoint returned HTTP 403. Do not retire a required
  context without a reviewed migration. No rules or launch flags change here.
- Compare runner use and end-to-end latency over similar changes. Reverting the CI
  change restores the prior workflow paths, checks and manual dispatch entry points.

## GetBlock checks

The [#1758 candidate](https://github.com/AuriaLABS/PulseDAG/pull/1758)
at `788eedf136e0232c5a69d64af84b56d91ddf2308` ran 34 workflows. Nine were GetBlock runs.
Eight P2P jobs consumed 674 seconds in total. The [daemon job](https://github.com/AuriaLABS/PulseDAG/actions/runs/50107994512)
consumed another 811 seconds. These are sums of job start-to-completion intervals.
Queue delays ranged from 2 to 237 seconds for those nine jobs. The same changed paths
select two GetBlock jobs here. Post-change runner time, billing and overall savings
still need separate measurements.

Both workflows accept manual dispatch and use the union of their source paths on PRs.
Each also watches its own definition and the shared checks. A change to a codec
alone avoids the daemon build. A change to the shared P2P library runs both.
Both use Ubuntu 24.04, Rust 1.91.0, read-only contents, exact candidate checkout,
no persisted credentials and no secrets. Each runs the full group without a job
filter or a permissive aggregate. Superseded first attempts on the same PR can
be cancelled. Manual runs and retries keep their own concurrency groups.

| Old file | Old job | Destination |
| --- | --- | --- |
| `network-getblock-ci-pilot.yml` | `consolidated-noise-getblock-parity` | P2P |
| `v3-direct-getblock-accepted-snapshot-probe.yml` | `accepted-snapshot-one-shot` | P2P |
| `v3-direct-getblock-atomic-noise-roundtrip.yml` | `atomic-daemon-bound-noise-roundtrip` | P2P |
| `v3-direct-getblock-codec-lock-probe.yml` | `offline-scope-lock-and-codec` | P2P |
| `v3-direct-getblock-daemon-authority-probe.yml` | `accepted-only-daemon-authority` | Daemon |
| `v3-direct-getblock-daemon-delivery-probe.yml` | `authenticated-daemon-delivery` | P2P |
| `v3-direct-getblock-daemon-ticket-snapshot-probe.yml` | `daemon-ticket-accepted-snapshot` | Daemon |
| `v3-direct-getblock-dispatch-probe.yml` | `dormant-transport-id-correlation` | P2P |
| `v3-direct-getblock-full-duplex-test-only.yml` | `authenticated-full-duplex-loopback-only` | P2P |
| `v3-direct-getblock-inbound-accepted-dag-probe.yml` | `offline-authenticated-accepted-dag-only` | P2P |
| `v3-direct-getblock-local-identity-probe.yml` | `unique-local-getblock-ids` | P2P |
| `v3-direct-getblock-noise-failure-local-cleanup.yml` | `authenticated-noise-failure-local-cleanup` | P2P |
| `v3-direct-getblock-noise-loopback-probe.yml` | `ephemeral-noise-accepted-dag-roundtrip` | P2P |
| `v3-direct-getblock-outbound-swarm-probe.yml` | `outbound-only-real-swarm` | P2P |
| `v3-direct-getblock-outbound-tickets-probe.yml` | `authenticated-outbound-ticket-regressions` | P2P |
| `v3-direct-getblock-real-noise-daemon-response-lane.yml` | `real-noise-daemon-accepted-response-lane` | Daemon |
| `v3-direct-getblock-real-sender-gated-probe.yml` | `dormant-real-noise-getblock-sender` | P2P |
| `v3-direct-getblock-response-channel-probe.yml` | `offline-authenticated-response-channel` | P2P |
| `v3-direct-getblock-swarm-bindings-probe.yml` | `swarm-bound-id-probe` | P2P |
| `v3-direct-getblock-swarm-event-sanitization-probe.yml` | `no-raw-direct-getblock-events` | P2P |
| `v3-direct-getblock-swarm-lifecycle-probe.yml` | `bound-to-real-swarm-lifecycle` | P2P |
| `v3-getblock-gossipsub-failure-local-ticket.yml` | `getblock-local-ticket-publish-failure` | P2P |

- [P2P](../.github/workflows/network-getblock-p2p.yml) keeps
  `consolidated-noise-getblock-parity` with a 75-minute limit, strict Clippy and
  20 test selectors. The lockfile artifact keeps its original name and seven-day
  retention. The pilot artifact keeps its name, default retention, SHA, Rust
  version, `noise.log` and `bindings.log`. Missing evidence fails the job.
- [Daemon](../.github/workflows/network-getblock-daemon.yml) keeps
  `real-noise-daemon-accepted-response-lane` with a 60-minute limit, both locked
  compile checks and four test selectors. Its logs are uploaded separately.
- The other 20 job IDs become checks within these two jobs. The original source
  assertions still run. The shared [activation guard](../scripts/check_getblock_no_activation.py)
  checks both production files and the public configuration. The [test driver](../scripts/run_getblock_tests.sh)
  retains each distinct Cargo filter per group and fails on a missing or ambiguous
  summary, too few tests, ignored tests or a nonzero Cargo exit. The two groups
  share the Noise and response-channel probes so each can run independently.

## Native-v3 GetBlock candidates and recovery (follow-up)

The separate [native P2P workflow](../.github/workflows/network-native-getblock-p2p.yml)
groups the remaining small candidate-only probes. The accepted reader and
32-envelope Noise integration remain independent because they build the daemon
and RocksDB and the latter exercises five peers and exported recovery state.

| Old file | Old job | Replacement job |
| --- | --- | --- |
| `v3-native-getblock-candidate-inert.yml` | `native-v3-getblock-candidate` | `native-v3-correlation` |
| `v3-native-getblock-correlation-inert.yml` | `native-v3-correlation` | `native-v3-correlation` |
| `v3-native-noise-pull-coordinator-inert.yml` | `native-v3-noise-coordinator` | `native-v3-correlation` |

- A manual run of the replacement executes all five distinct useful selectors.
  PRs against any base retain the union of the three old path filters, with
  additional coverage of the shared guard inputs, lockfile and P2P manifest.
  The two heavyweight workflows retain their original routes and also watch
  changes to the guard implementations. No push or schedule is added.
- The [driver](../scripts/run_native_getblock_tests.sh) keeps independent log
  groups and requires at least 4 candidate, 4 correlation, 11 recovery, 4
  controller and 1 real two-Swarm passing tests. The candidate filter runs
  against the library containing the four tests. The strict all-targets Clippy
  check continues to cover integration targets. All five scopes execute even
  if one fails. A zero, short, ignored, duplicate, interrupted or failed result
  fails the job. The 45-minute timeout allows the combined scopes.
- The three native groups use [shared source guards](../scripts/check_native_getblock_inert.py)
  based on the existing direct-GetBlock activation check. Forbidden imports or
  calls, missing or undecodable input files, an absent accepted-reader module
  and enabled public configuration fail closed. Explicit reads replace the
  old negated greps, whose failures could be hidden by later commands. The
  guard is a source-level regression only.
- The unaffected accepted-reader and Noise-32 Rust, lockfile and recovery
  evidence commands stay byte-for-byte identical. The full five-peer and
  restart evidence still runs on a separate runner.
- #1799 passed 11 workflows, 17 checks and automated code review on the exact
  head. All 24 distinct historical test names passed. The old entry points were
  removed in the merge, whose tree matches the reviewed local rehearsal.

## Independent PoW and header oracle follow-up (POW-01)

[The proposed consensus oracle workflow](../.github/workflows/consensus-pow-oracles.yml)
shares one exact-head, pinned Rust 1.91.0 build across four named unit tests.
The separate Python references and the historical old-work rejection pin are
retained unchanged.

| Old file | Old job | Replacement job |
| --- | --- | --- |
| `v3-dormant-compact-target-oracle.yml` | `independent-compact-target-256` | `independent-pow-header-oracles` |
| `v3-dormant-header-hash-oracle.yml` | `independent-header-sha` | `independent-pow-header-oracles` |
| `v3-dormant-kheavyhash-oracle.yml` | `independent-full-kheavyhash` | `independent-pow-header-oracles` |

- Preserve the union of existing PR paths for all base branches and push paths
  into main. Also watch the pinned toolchain, driver, native KHeavyHash source
  and core module declarations. No manual or scheduled trigger is added.
- The [driver](../scripts/run_pow_oracle_tests.sh) runs all four named tests
  with `--locked` and `--exact`. It rejects missing, ambiguous, ignored or
  unsuccessful results and keeps the remaining selectors observable after a
  failed one.
- The independent Python checks run separately and retain the original normal
  and optimized KHeavyHash self-tests. After successful checkout and SHA
  verification, a failed reference does not suppress later reference or Rust
  checks. The job still fails. A cancelled job does not start more checks.
- Retain the independent proof that the historical KHeavyHash-valid header fails
  the PulseHash difficulty target. This is diagnostic evidence for POW-01.
  The active PulseHash candidate, GHOSTDAG, GPU and monetary gates remain
  separate and unchanged. No native admission or production setting changes.
- #1802 passed all 15 checks and automated code review on the exact head.
  All four historical Rust names and the independent Python references passed.
  The three retired workflow definitions were removed in that merge.

## Native DAG and symbolic policy oracle follow-up

Keep the lightweight Python references distinct from the Rust compilation.
The five diagnostic workflows map to the following two checks.

| Old file | Old job | Destination |
| --- | --- | --- |
| `v3-dormant-anticone-matrix.yml` | `dormant-anticone-matrix` | Native DAG Rust |
| `v3-dormant-native-merge-set-regression.yml` | `dormant-merge-set-only` | Native DAG Rust |
| `v3-dormant-topology-oracle.yml` | `topology-only` | Symbolic Python |
| `v3-dormant-work-policy-candidates.yml` | `work-policy-candidates` | Symbolic Python |
| `v3-native-ghostdag-symbolic-preflight.yml` | `frozen-symbolic-policy` | Symbolic Python (same file and job) |

- [Rust](../.github/workflows/consensus-native-dag-oracles.yml) retains all
  six original selectors, including the separately observable arrival-order
  and all-parent subsets. The [driver](../scripts/run_native_dag_oracle_tests.sh)
  requires the original exact counts and at least five pairwise and 14 full
  merge-set tests. The named result count must match the single clean summary.
  An invalid scope fails the job while the other selectors remain observable.
- The two old Rust groups share one Rust 1.91.0 installation, format check,
  cache and strict core all-targets Clippy. The union of the original source
  paths runs the full group. This extends the anticone and Clippy checks to
  header/PoW-only changes and PRs with a non-main base.
- [Symbolic Python](../.github/workflows/v3-native-ghostdag-symbolic-preflight.yml)
  keeps the original dispatch path, display name, exact checkout and delay
  model artifact name and 14-day retention. All five original Python command
  blocks execute, retaining the normal and optimized checks. After verified
  checkout, a failure in one reference does not suppress the other references.
  Upload the delay output only if its own step succeeds. Manual runs now
  include the topology and work references. No new dispatch or schedule.
- Preserve all original source routes and extend them to the shared driver,
  manifest and toolchain dependencies. Both consolidated groups use their
  source path union and the PR base restriction of their broader old workflow.
  Push remains limited to main.
- These are diagnostic GHOSTDAG and work-policy checks. No change to active
  consensus, empirical delay claims, approved network identity or launch
  state. Retire the four superseded paths only after exact-head CI and review.

## Task39 replay and storage

[Task39 replay](../.github/workflows/task39-replay.yml) always runs the four jobs
independently on PRs targeting `main`. All four keep their job IDs, check names,
Ubuntu runners, pinned Rust 1.91.0, read-only permissions, exact head and tree
checks, evidence validation and 14-day artifact retention. This reduces workflow
notifications and leaves the amount of replay work per PR unchanged.

Use `task39-replay.yml` for manual runs and choose one `phase`. An empty
`block_count` uses that phase's original default. Only the foundation phase uses
`permutation_window`, which defaults to 32. The dedicated million-block and
cadence evidence workflows remain separate.

| Old file | Job ID | Manual phase | PR blocks | Manual default | Timeout (min) |
| --- | --- | --- | ---: | ---: | ---: |
| `task39-million-replay.yml` | `replay-foundation` | `foundation` | 4096 | 1000000 | 120 |
| `task39-production-valid-replay.yml` | `production-valid-replay` | `streaming` | 4096 | 1000000 | 120 |
| `task39-snapshot-prune.yml` | `snapshot-prune` | `snapshot-prune` | 4096 | 4096 | 120 |
| `task39-parallel-valid.yml` | `production-valid-parallel` | `parallel` | 1024 | 4096 | 360 |

## Historical inventory after the first GetBlock and Task39 proposal

The archived counts and paths in this section illustrate that proposal. Use the
tracked workflow directory at the exact candidate SHA for current counts.

### Security / release / operations (18)

- `dependency-audit.yml`
- `isolated-dependency-audit.yml`
- `native-decoder-fuzz-campaign.yml`
- `native-decoder-fuzz.yml`
- `pre-release-verification.yml`
- `release-binaries.yml`
- `task789-patched-windows-artifact.yml`
- `v3-compiled-unmaintained-debt-guard.yml`
- `v3-dalek-remediation-resolver-probe.yml`
- `v3-evidence-ledger.yml`
- `v3-packaged-dalek-backend-provenance.yml`
- `v3-public-testnet-identity-shape-gate.yml`
- `v3-snow-registry-remediation.yml`
- `v3-tls-zlib-lock-candidate.yml`
- `v3-yanked-lock-candidate.yml`
- `v3-zstd-tokio-lock-candidate.yml`
- `v1_0_0_observability.yml`
- `v1_0_0_public_hardening.yml`

### Quality / build (6)

- `lint.yml`
- `miner-smoke.yml`
- `node-smoke.yml`
- `repository_hygiene.yml`
- `v1_0_0_single_node_profile.yml`
- `v1_0_0_workspace_validation.yml`

### Consensus / monetary / crypto / mining (76)

- `ed25519-consensus-edge-cases.yml`
- `gd08-hybrid-ordinary-corpus.yml`
- `native-v3-gd08-reward-preview-inert.yml`
- `native-v3-gd08-signed-tip-root-trial.yml`
- `native-v3-gd08-zero-genesis-bootstrap-inert.yml`
- `native-v3-hybrid-reward-claim.yml`
- `native-v3-hybrid-utxo-spend.yml`
- `native-v3-linear-monetary-replay-inert.yml`
- `pow-pulsehash-candidate.yml`
- `pq02-ml-dsa-65.yml`
- `pq04-hybrid-mempool-stable-txid.yml`
- `pq10-hybrid-authorization-cost.yml`
- `pq12-dossier-consistency.yml`
- `task1042-pulsescript-vm-foundation.yml`
- `task1043-based-app-state.yml`
- `task30-miner-pow-taxonomy.yml`
- `task30-pow-budget-diagnostic.yml`
- `task30-prepared-pow.yml`
- `task37-mining-protocol-v3.yml`
- `task38-accelerator-scheduler-phase6.yml`
- `task38-accelerator-telemetry-phase7.yml`
- `task38-amd-opencl-discovery-phase12.yml`
- `task38-amd-opencl-equivalence-phase9.yml`
- `task38-amd-opencl-multidevice-phase13.yml`
- `task38-amd-opencl-runtime-phase10.yml`
- `task38-amd-opencl-wiring-phase11.yml`
- `task38-amd-opencl-worker-recovery-phase14.yml`
- `task38-cuda-backend-wiring.yml`
- `task38-cuda-multidevice-phase18.yml`
- `task38-cuda-watchdog-phase22.yml`
- `task38-cuda-worker-recovery-phase20.yml`
- `task38-gpu-nonce-partition.yml`
- `task38-loopback-transport-phase17.yml`
- `task38-mixed-vendor-phase19.yml`
- `task38-no-gpu-consensus-shortcut-phase8.yml`
- `task38-nonce-target-boundaries-phase7.yml`
- `task38-nvidia-cuda-driver-launch.yml`
- `task38-nvidia-cuda-equivalence.yml`
- `task38-nvidia-cuda-protocol-search.yml`
- `task38-nvidia-cuda-runtime-discovery.yml`
- `task38-packaged-gpu-runtime-phase23.yml`
- `task38-physical-gpu-equivalence-phase21.yml`
- `task38-physical-packaged-evidence-phase24.yml`
- `task38-reconnect-foundation-phase15.yml`
- `task38-reconnect-runtime-phase16.yml`
- `task39-cadence-evidence.yml`
- `task39-million-exact-candidate.yml`
- `task39-replay.yml`
- `v3-dormant-anticone-matrix.yml`
- `v3-dormant-compact-target-oracle.yml`
- `v3-dormant-contract-readiness.yml`
- `v3-dormant-ghostdag-core-probe.yml`
- `v3-dormant-header-hash-oracle.yml`
- `v3-dormant-kheavyhash-oracle.yml`
- `v3-dormant-native-merge-set-regression.yml`
- `v3-dormant-topology-oracle.yml`
- `v3-dormant-work-policy-candidates.yml`
- `v3-gd08-order-kernel.yml`
- `v3-gd08-signed-duplicate-fee-preview.yml`
- `v3-ghostdag-forged-score-parents.yml`
- `v3-ghostdag-k32-k33-real-pow.yml`
- `v3-kaspa-free-pow-reference.yml`
- `v3-monetary-finality-reorg-regression.yml`
- `v3-monetary-policy.yml`
- `v3-monetary-reachability.yml`
- `v3-native-firstseen-trace-research.yml`
- `v3-native-gd08-order-crosslang-test-only.yml`
- `v3-native-ghostdag-adversarial-real-pow.yml`
- `v3-native-ghostdag-symbolic-preflight.yml`
- `v3-native-pow-runtime-migration.yml`
- `v3-native-trace-header-pow-binding.yml`
- `v3-real-pow-weighted-fork.yml`
- `v3-reward-claim-maturity-utxo-preview.yml`
- `v3-signed-cold-frame-replay.yml`
- `v3-signed-spend-aba-evidence.yml`
- `v3-untrusted-ghostdag-cache-retarget.yml`

### Network / recovery (26)

- `network-getblock-daemon.yml`
- `network-getblock-p2p.yml`
- `p2p-saturation-recovery-evidence.yml`
- `p2p_real_runtime_regression.yml`
- `soak-smoke-24h.yml`
- `task27-acceptance.yml`
- `task28-acceptance.yml`
- `task29-acceptance.yml`
- `task30-acceptance.yml`
- `task30-adversarial-runtime.yml`
- `task31-packaged-recovery.yml`
- `testnet-3nodes.yml`
- `v2_3_0_lag_injection_gate.yml`
- `v2_3_0_mempool_tx_relay_gate.yml`
- `v2_3_0_staged_network_gate.yml`
- `v3-compact-relay-multinode-evidence.yml`
- `v3-gossipsub-five-node-star-rejoin-test-only.yml`
- `v3-gossipsub-sync-rejoin-test-only.yml`
- `v3-native-accepted-getblock-readonly-inert.yml`
- `v3-native-first-network-32pow-replica-test-only.yml`
- `v3-native-getblock-candidate-inert.yml`
- `v3-native-getblock-correlation-inert.yml`
- `v3-native-noise-32-getblock-candidates.yml`
- `v3-native-noise-pull-coordinator-inert.yml`
- `v3-real-gossipsub-remote-sync-subscription-evidence.yml`
- `v1_0_0_direct_peer_accounting.yml`

### Wallet / API (2)

- `rpc-ci.yml`
- `v3-wallet-custody-closeout.yml`

### Storage / checkpoints (9)

- `v2_3_0_prune_restart_rejoin_gate.yml`
- `v3-checkpoint-generation-witness.yml`
- `v3-dormant-atomic-prune-frontier.yml`
- `v3-dormant-checkpoint-external-anchor.yml`
- `v3-fast-sync.yml`
- `v3-gd08-signed-checkpoint-suffix.yml`
- `v3-native-checkpoint-external-signature.yml`
- `v3-prune-ghostdag-checkpoint-differential.yml`
- `v3-signed-26header-prune-checkpoint-trial.yml`

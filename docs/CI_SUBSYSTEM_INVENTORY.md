# CI consolidation inventory — ENG-03 (#1623)

Baseline: `e0e669f4e5af555a15b3a024973647942fcab79e`, 2026-12-05. Enumerated all 147 YAML files under `.github/workflows` at this commit. This is a proposed **file-level** routing map only, not a workflow migration or evidence that all jobs are enabled. Mixed-scope jobs must be split or explicitly cross-mapped during the next review.

| Proposed subsystem | Existing workflow files |
| --- | ---: |
| Security / release / operations | 15 |
| Quality / build | 6 |
| Consensus / monetary / crypto / mining | 70 |
| Network / recovery | 44 |
| Wallet / API | 2 |
| Storage / checkpoints | 10 |
| **Total** | **147** |

## Migration gates

- Record every current job/check name, event and path filter, matrix, required status, permission, artifact, retention period and scheduled/dispatch semantics before changing it. Files in this inventory may contain cross-subsystem gates.
- Use reusable workflow/job definitions and keep required checks stable or migrate branch protection explicitly; an omitted, cancelled or skipped required check must not become a passing aggregate.
- Start with a narrow old/new parallel trial. Compare success, deliberate failure and skipped-path cases, Linux/Windows evidence and exact-head checkout. Keep long, manual and scheduled jobs independent where appropriate.
- Measure workflow count, runner minutes, critical-path duration and evidence parity. Remove no file before reviewed parity. Preserve all launch gates; no monetary or contract activation.
- This inventory does not include later unmerged branches (including #1625/#1626). Refresh it against the exact migration baseline.

## Security / release / operations (15)

- `dependency-audit.yml`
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
- `v3_0_0_observability.yml`
- `v3_0_0_public_hardening.yml`

## Quality / build (6)

- `lint.yml`
- `miner-smoke.yml`
- `node-smoke.yml`
- `repository_hygiene.yml`
- `v3_0_0_single_node_profile.yml`
- `v3_0_0_workspace_validation.yml`

## Consensus / monetary / crypto / mining (70)

- `native-v3-gd08-reward-preview-inert.yml`
- `native-v3-gd08-signed-tip-root-trial.yml`
- `native-v3-gd08-zero-genesis-bootstrap-inert.yml`
- `native-v3-linear-monetary-replay-inert.yml`
- `pq02-ml-dsa-65.yml`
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
- `task39-million-replay.yml`
- `task39-parallel-valid.yml`
- `task39-production-valid-replay.yml`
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

## Network / recovery (44)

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
- `v3-direct-getblock-accepted-snapshot-probe.yml`
- `v3-direct-getblock-atomic-noise-roundtrip.yml`
- `v3-direct-getblock-codec-lock-probe.yml`
- `v3-direct-getblock-daemon-authority-probe.yml`
- `v3-direct-getblock-daemon-delivery-probe.yml`
- `v3-direct-getblock-daemon-ticket-snapshot-probe.yml`
- `v3-direct-getblock-dispatch-probe.yml`
- `v3-direct-getblock-full-duplex-test-only.yml`
- `v3-direct-getblock-inbound-accepted-dag-probe.yml`
- `v3-direct-getblock-local-identity-probe.yml`
- `v3-direct-getblock-noise-failure-local-cleanup.yml`
- `v3-direct-getblock-noise-loopback-probe.yml`
- `v3-direct-getblock-outbound-swarm-probe.yml`
- `v3-direct-getblock-outbound-tickets-probe.yml`
- `v3-direct-getblock-real-noise-daemon-response-lane.yml`
- `v3-direct-getblock-real-sender-gated-probe.yml`
- `v3-direct-getblock-response-channel-probe.yml`
- `v3-direct-getblock-swarm-bindings-probe.yml`
- `v3-direct-getblock-swarm-event-sanitization-probe.yml`
- `v3-direct-getblock-swarm-lifecycle-probe.yml`
- `v3-getblock-gossipsub-failure-local-ticket.yml`
- `v3-gossipsub-five-node-star-rejoin-test-only.yml`
- `v3-gossipsub-sync-rejoin-test-only.yml`
- `v3-native-accepted-getblock-readonly-inert.yml`
- `v3-native-first-network-32pow-replica-test-only.yml`
- `v3-native-getblock-candidate-inert.yml`
- `v3-native-getblock-correlation-inert.yml`
- `v3-native-noise-32-getblock-candidates.yml`
- `v3-native-noise-pull-coordinator-inert.yml`
- `v3-real-gossipsub-remote-sync-subscription-evidence.yml`
- `v3_0_0_direct_peer_accounting.yml`

## Wallet / API (2)

- `rpc-ci.yml`
- `v3-wallet-custody-closeout.yml`

## Storage / checkpoints (10)

- `task39-snapshot-prune.yml`
- `v2_3_0_prune_restart_rejoin_gate.yml`
- `v3-checkpoint-generation-witness.yml`
- `v3-dormant-atomic-prune-frontier.yml`
- `v3-dormant-checkpoint-external-anchor.yml`
- `v3-fast-sync.yml`
- `v3-gd08-signed-checkpoint-suffix.yml`
- `v3-native-checkpoint-external-signature.yml`
- `v3-prune-ghostdag-checkpoint-differential.yml`
- `v3-signed-26header-prune-checkpoint-trial.yml`

## First same-SHA parity pilot — direct GetBlock Noise

The existing atomic Noise roundtrip and ephemeral Noise loopback workflows both run the same integration test target, independently building the P2P crate on Ubuntu 24.04 with Rust 1.91.0. The atomic workflow additionally runs the swarm-bindings unit tests. The pilot `network-getblock-ci-pilot.yml` combines their exact-head checks, all source/config non-activation guards, format and lock checks, and both test scopes in one runner. It requires positive executed-test counts and retains SHA/toolchain/test logs. Existing workflow job IDs, commands and triggers remain unchanged except for adding the pilot workflow path to both legacy path filters so all three run on the same candidate. No branch protection changes.

| Original workflow | Required job | Preserved by pilot |
| --- | --- | --- |
| v3-direct-getblock-atomic-noise-roundtrip.yml | atomic-daemon-bound-noise-roundtrip | exact SHA; daemon issue/delivery markers; outbound only; contracts disabled; fmt; Noise integration and swarm bindings unit tests; unchanged lock |
| v3-direct-getblock-noise-loopback-probe.yml | ephemeral-noise-accepted-dag-roundtrip | exact SHA; inbound test marker; outbound only; no live dispatch; P2P/contracts disabled; same Noise integration test; fmt; unchanged lock |

Compare actual job/test counts, conclusions and elapsed runner minutes on the exact candidate. A positive run alone is insufficient to retire originals: deliberate failure and skipped-path/required-check behavior must be independently tested, then branch protection reviewed. Until then both legacy workflows remain. The pilot adds temporary CI cost; savings are not claimed until measured after safe retirement.

## Guard consolidation follow-up — 2026-12-06

The pilot now calls `scripts/check_getblock_no_activation.py` and runs its two
positive and thirteen negative source/config fixtures before the real tests.
It supports both the existing monolithic source and #1640's proposed module,
requires a single exact hard-OFF declaration in the owner, an outbound-only
protocol entry, no Full or direct send marker in either production file, and
one false assignment for each launch config flag. This supplements source
checks; it does not prove runtime reachability or replace tests. Original
workflows retain their gates, job names and commands. No workflow retirement
or branch-protection change is authorized by this pilot. Compare fresh
same-head evidence and skipped/required-check behavior after #1640 lands.

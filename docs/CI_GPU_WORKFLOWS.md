# Task 38 GPU check migration (ENG-03, #1623)

Review baseline `c32f6e1f39f71dd0103e1eb7cce3d75e22428ec4`. This is a proposed
replacement. Retain the old checks on the default branch until parity, required
contexts, merge-queue requirements and the migration have been reviewed.

## Scope

| Task 38 metric | Baseline | Proposal |
| --- | ---: | ---: |
| Workflow files | 26 | 4 |
| Job definitions | 35 | 26 |
| Runner jobs for a PR touching every scope, including matrices | 57 | 40 |

The software workflow replaces 23 files with 20 jobs plus selection and
verification. It shares setup, canonical vectors, CUDA kernel compilation,
runtime probing and matching Cargo commands within each job. Linux and Windows
retain their original runner labels. All matrices have fail-fast disabled.
The other three workflows and their triggers are unchanged.

- The consensus independence audit stays separate.
- The packaged miner continues to verify the GPU build and manifest on both operating systems.
- The evidence workflow still builds the candidate-bound PTX before its package matrix. It retains PTX and probe artifacts for 14 days.

All four workflows use read-only repository contents. Software CI neither
requires a physical GPU nor certifies hardware execution, mining or launch.
No schedule, manual trigger or deployment is introduced.

## Required check review

The software workflow is `Mining / GPU software contracts (Task 38)`. Its
aggregate check is `GPU software contracts`. The table maps the original
workflow stems and job IDs to the proposed IDs. Read each position in order.
Matrix jobs still expand on both systems. Several displayed names change.
Check the actual repository protection settings and check names before migration.
The aggregate is path-filtered and cannot be made universally required without
addressing PRs outside its paths. Neither version subscribes to `merge_group`.

| Original workflow | Original jobs | Proposed jobs |
| --- | --- | --- |
| `task38-accelerator-scheduler-phase6` | `accelerator-scheduler-contract` | `accelerator-probes` |
| `task38-accelerator-telemetry-phase7` | `accelerator-telemetry-contract` | `accelerator-probes` |
| `task38-amd-opencl-discovery-phase12` | `discovery-contract` | `opencl-contracts` |
| `task38-amd-opencl-equivalence-phase9` | `canonical-vector-contract`, `amd-opencl-compile` | `canonical-vector-contract`, `amd-opencl-compile` |
| `task38-amd-opencl-multidevice-phase13` | `multidevice-contract` | `opencl-contracts` |
| `task38-amd-opencl-runtime-phase10` | `rust-runtime-contract`, `canonical-opencl-source` | `opencl-contracts`, `canonical-opencl-source` |
| `task38-amd-opencl-wiring-phase11` | `software-wiring-contract` | `opencl-contracts` |
| `task38-amd-opencl-worker-recovery-phase14` | `worker-recovery-software-contract` | `opencl-contracts` |
| `task38-cuda-backend-wiring` | `software-wiring-contract` | `software-wiring-contract` |
| `task38-cuda-multidevice-phase18` | `cuda-multidevice-contract` | `cuda-workers` |
| `task38-cuda-watchdog-phase22` | `cuda-watchdog-software-contract`, `cross-platform-watchdog-build` | `cuda-watchdog-software-contract`, `cross-platform-watchdog-build` |
| `task38-cuda-worker-recovery-phase20` | `cuda-worker-recovery-software-contract` | `cuda-workers` |
| `task38-gpu-nonce-partition` | `task38-gpu-nonce-partition` | `task38-gpu-nonce-partition` |
| `task38-loopback-transport-phase17` | `loopback-transport` | `loopback-transport` |
| `task38-mixed-vendor-phase19` | `mixed-vendor-contract` | `mixed-vendor-contract` |
| `task38-no-gpu-consensus-shortcut-phase8` | `consensus-accelerator-independence` | Unchanged |
| `task38-nonce-target-boundaries-phase7` | `nonce-target-boundary-contract` | `nonce-target-boundary-contract` |
| `task38-nvidia-cuda-driver-launch` | `cuda-driver-launch-contract`, `cuda-launch-ptx-contract`, `driver-launch-contract`, `ptx-module-contract` | `cuda-driver-launch-contract`, `cuda-ptx-contracts`, `cuda-runtime-contract`, `cuda-ptx-contracts` |
| `task38-nvidia-cuda-equivalence` | `canonical-vector-contract`, `nvidia-cuda-compile` | `canonical-vector-contract`, `nvidia-cuda-compile` |
| `task38-nvidia-cuda-protocol-search` | `canonical-protocol-search-contract`, `existing-cuda-kernel-compile` | `canonical-protocol-search-contract`, `nvidia-cuda-compile` |
| `task38-nvidia-cuda-runtime-discovery` | `cuda-runtime-contract` | `cuda-runtime-contract` |
| `task38-packaged-gpu-runtime-phase23` | `packaged-gpu-miner` | Unchanged |
| `task38-physical-gpu-equivalence-phase21` | `physical-equivalence-probe-software-contract` | `physical-equivalence-probe-software-contract` |
| `task38-physical-packaged-evidence-phase24` | `cuda-ptx-module`, `evidence-package` | Unchanged |
| `task38-reconnect-foundation-phase15` | `reconnect-foundation-contract` | `reconnect-contracts` |
| `task38-reconnect-runtime-phase16` | `reconnect-runtime-contract` | `reconnect-contracts` |

## Routing and verification

`scripts/task38_ci.py` retains the source path filters. PRs use the merge
base and candidate, pushes use the before and after commits. Both paths of
a rename count. Missing history or changes to the selector, setup action,
workflow or tests select every scope allowed for the event.

- Non-main PRs select only applicable nonce partition, loopback and CUDA vector scopes.
- OpenCL discovery, multi-device and recovery remain PR-only.
- OpenCL wiring and reconnect foundation retain their two distinct branch-specific pushes.
- New first-attempt PR runs supersede stale first attempts in this workflow.
  Pushes and retries have isolated concurrency groups.

Every software job checks out and verifies the clean candidate SHA.
Cargo test filters must run at least one passing test and exit successfully.
The final job recomputes selection and rejects missing jobs, unexpected runs,
changed plans, and skipped, failed or cancelled selected jobs. The union of
paths can trigger only the two routing jobs for a branch with no matching
contracts. A narrow change can therefore add two short Linux jobs.

| Example PR to main | Workflows before → after | Runner jobs before → after |
| --- | ---: | ---: |
| `Cargo.lock` | 9 → 4 | 20 → 18 |
| `apps/pulsedag-miner/src/accelerator_scheduler.rs` | 12 → 3 | 24 → 20 |
| `apps/pulsedag-miner/src/main.rs` | 10 → 3 | 21 → 23 |
| `apps/pulsedag-miner/cuda/kheavyhash.cu` | 6 → 3 | 15 → 15 |

These are static counts. Compare successful and deliberately failing
old/new runs, queue wait, elapsed time, runner minutes and evidence on
representative PRs before rollout. Run `python3 -B scripts/tests/test_task38_ci.py`
for local routing, diff and negative gate tests.

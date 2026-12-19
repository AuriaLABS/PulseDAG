# PulseDAG v3 developer guide

Revision: 2026-12-17. This is a development guide, not a launch procedure. The first public network is not launched; the active software target is v1.0.0 using initial protocol v3. See [roadmap](ROADMAP_V1_0_0.md) and [contributing rules](../CONTRIBUTING.md).

## Work on one exact candidate

Use a clean checkout, record the full source SHA and toolchain, and isolate work on a small branch. Coordinate dependencies and avoid modifying another contributor's active branch. Use the committed Rust toolchain and lockfile. Rebase or recreate a candidate only with fresh evidence; do not carry green status across changed files/SHAs by assertion.

```sh
git rev-parse HEAD
rustc --version
cargo metadata --locked --format-version 1 > /tmp/pulsedag-metadata.json
cargo fmt --all -- --check
cargo check --workspace --locked
cargo test --workspace --locked
cargo clippy --workspace --all-targets -- -D warnings
bash scripts/repository_hygiene.sh --strict
```

Local command results must include return code and actual named-test outcomes. A filter that ran zero tests is not a pass. Full release/platform workflows are separate from these local commands.

## Critical-path map

| Boundary | Code area | Acceptance tracker |
| --- | --- | --- |
| Proof, compact target, selected work | `crates/pulsedag-core`; selected proof `pow_pulsehash_v1.rs` | #1628 |
| GHOSTDAG, hybrid transactions and GD-08 | `crates/pulsedag-core`; native consensus policy candidates | #1466, #1601 |
| Durable membership, journal, replay and atomic commit | `crates/pulsedag-storage` | #1466, #1367 |
| Node/P2P admission and recovery | `apps/pulsedagd`, `crates/pulsedag-p2p` | #1465, #1684 |
| Templates, submit and standalone CPU miner | `crates/pulsedag-rpc`, `apps/pulsedag-miner` | #1628 |
| Custody, signing and wallet evidence | `crates/pulsedag-wallet` | #1046, #1601 |
| Network and release identity | configs, scripts and CI | #1049, #1047, #1048 |

The owner [approved activation](POW_PULSEHASH_SELECTION_REVIEW.md#activation-decision) of PulseHash matrix v1.1 / Q64 / D=8 damping on 2026-12-19. The runtime switch is pending. Production K and the authenticated network identity remain open. Do not select algorithms from peer/RPC input. Never accept KHeavyHash as a public fallback. Keep historical fixtures explicitly labeled. Required hybrid Ed25519 AND ML-DSA-65 from genesis cannot be replaced with a classical-only intermediate public writer.

## Focused offline checks

The commands below are extracted from the [POW-01 workflow](../.github/workflows/pow-pulsehash-candidate.yml) at the 2026-12-17 source baseline. Run against the actual candidate, and use the exact workflow for all named test assertions and architectures:

```sh
cargo test --locked -p pulsedag-core --lib pow_pulsehash_v1
cargo test --locked -p pulsedag-core --lib pow_v3::tests::pulsehash_selected_
cargo test --locked -p pulsedag-wallet --lib pulsehash_d8_wallet_signatures
cargo test --locked -p pulsedag-wallet --features pulsehash-study --lib pulsehash_wallet_requires_authenticated_startup_binding
cargo test --locked -p pulsedagd --features pulsehash-study --test pulsehash_startup_check
cargo test --locked -p pulsedag-storage --lib native_accepted_disk_v3::tests::serialized_native_ -- --nocapture
cargo test --locked -p pulsedag-rpc --features pulsehash-study --test pulsehash_d8_rpc_study
python3 scripts/pulsehash_mixed_study.py
python3 scripts/test_pulsehash_rocksdb.py
```

These exercise dormant/offline components. They do not start an approved public monetary network. Record x86-64/ARM64 reproducibility and exact named verification tests. Preserve CI evidence, independent oracle pins and negative cases; do not interpret a feature flag or success response as production admission. Benchmark energy only with actual measurements and disclose unavailable metrics.

## Review and handoff

For each PR record: base/head/tree SHA, changed boundary, invariants, positive/negative tests, exact CI run links, review head and findings, merge or supersession status, post-merge validation, and remaining blocker. Update the issue only with verified evidence and explain any experimental scope. A signed PulseHash-valid header alone is not economic acceptance; a recovered state must be committed only through the future authoritative serialized GD-08 writer.

No network configuration, tag/release, mining guard or contract activation may be changed just to pass a test. Keep testnet/mainnet NO-GO until the separate #781 decisions. No external outreach or publication of development materials before authorized public launch.

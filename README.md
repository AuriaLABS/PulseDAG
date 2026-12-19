# PulseDAG v1.0.0

PulseDAG is a native proof-of-work DAG cryptocurrency under development for its **first public network**. The first network will be a public testnet, followed by an independently authorized mainnet. No earlier network has been deployed; no backward network compatibility or chain migration is required. The software candidate is v1.0.0.

PulseDAG 1.0.0 is the public software release identity; native-v3 is its sole supported network protocol. The exact release/mainnet candidate is not frozen. A version bump or partial CI pass does not authorize a tag, GitHub Release, public-testnet launch, mainnet launch, or activation of disabled protocol features.

## Current state

- Repository version: `v1.0.0`.
- Cargo workspace version: `1.0.0`.
- Candidate decision: `PENDING_EXACT_CANDIDATE_EVIDENCE`.
- Active CI/readiness target: v1.0.0 only.
- Sole supported network/consensus protocol: native-v3 (the initial and only protocol). The implementation target is native-v3 GHOSTDAG, PulseHash matrix v1.1 with Q64 work and D=8 retarget damping, and deterministic hybrid-authorized UTXO monetary admission.
- The owner selected PulseHash on 2026-12-16 and [approved its activation](docs/POW_PULSEHASH_SELECTION_REVIEW.md#activation-decision) on 2026-12-19. Activation is approved; the production integration and exact-candidate evidence remain pending. The CPU verifier, hybrid frames and signed RocksDB replay have offline coverage. The live consensus and monetary writer still require integration. Native-v3 permits one proof with no KHeavyHash fallback.
- Public testnet target: 2027-03-31, conditional on exact-candidate evidence and explicit GO in [#781](https://github.com/AuriaLABS/PulseDAG/issues/781). Mainnet requires a separate GO.
- Fresh v3 chain/genesis identity is required before launch; the final identity is not frozen.
- External standalone miner remains separate from `pulsedagd`.
- `v1.0.0` tag: not created.
- GitHub Release publication: not authorized.
- `public_testnet_ready=false`.
- `thirty_day_public_testnet_clock_started=false`.
- The owner [approved and authorized the GD-08 monetary authority](docs/MONETARY_POLICY_V3_0_0.md#gd-08-monetary-authority) on 2026-12-19. The production writer remains pending and monetary mining is off.
- Default high cadence remains disabled until its v3 evidence gate passes.
- `contracts_enabled=false`.
- Applicable prototype regression fixtures may be retained temporarily, but cannot establish native monetary acceptance.

## Start here

- [PulseDAG 1.0.0 roadmap and current engineering status](docs/ROADMAP_1_0_0.md)
- [PulseHash selection and integration status](docs/POW_PULSEHASH_SELECTION_REVIEW.md)
- [Native PoW replacement plan](docs/NATIVE_POW_REPLACEMENT_PLAN.md)
- [Version matrix](docs/VERSION_MATRIX.md)
- [Documentation index](docs/README.md)
- [Technical whitepaper draft](docs/WHITEPAPER_DRAFT.md)
- [Developer guide](docs/DEVELOPER_GUIDE_V3.md)
- [Native operator quickstart](docs/runbooks/V3_OPERATOR_QUICKSTART.md)
- [Native wallet guide](docs/WALLET_GUIDE_V3.md)
- [Release preparation packet](docs/release/PUBLIC_TESTNET_RELEASE_PACKET.md)
- [Release evidence policy](docs/RELEASE_EVIDENCE.md)
- [Public-testnet burn-in gate](docs/BURN_IN_GATE.md)
- [First-network policy](docs/runbooks/V3_FIRST_NETWORK_NATIVE_ONLY.md)
- [Public testnet launch procedure](docs/runbooks/V3_0_0_TESTNET_FIRST_LAUNCH.md)
- [Binary installation](docs/INSTALL_BINARIES.md)

## Development

```bash
cargo fmt --all -- --check
cargo check --workspace --locked
cargo test --workspace --locked
cargo clippy --workspace --all-targets -- -D warnings
```

Repository structure and version-surface checks are enforced by:

```bash
bash scripts/repository_hygiene.sh --strict
```

All new release/readiness evidence must be bound to the exact v1.0.0 candidate SHA. Earlier development evidence may support applicable regression or provenance, but cannot establish launch readiness.

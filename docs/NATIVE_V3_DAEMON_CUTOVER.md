# Daemon transition to the sole native-v3 protocol

Status: offline preflight only. Software release target 1.0.0; protocol native-v3.
Public testnet and mainnet NO-GO. Monetary mining OFF. Contracts INACTIVE.
Refs #1524, #1815, #1049, #1812, #1466, #1628, #781.

## First increment

The feature-gated diagnostic reconstructs the already published **header-only**
K=32 / eight-parent Q64 D=8 study identity from native nanosecond genesis and
the existing canonical pre-genesis recipe, not from caller-provided hashes.
It checks both selected proof/rule file commitments, recomputes the closed
study configuration digest, builds the zero-allocation unmined genesis under
the derived chain ID, and checks bounded PulseHash matrix initialization. It
compares these outputs with independent local pins. It exits before daemon
configuration, RocksDB open, RPC/P2P, monetary state or mining. Its output
does not authenticate a signer and cannot authorize runtime.

```sh
cargo run --locked -p pulsedagd --features pulsehash-study -- \
  --check-native-v3-identity study-testnet 1800000000000000001 \
  5abdfbc39d42151af90313a93a933e45c4114e385b4b81264baf8475576789fa \
  7ea33d8d142845095452a14160dbd86478b415d311dc708398101e0a6cb69be8 \
  4b035a48f80c55396dc41851c339585004df4988b5582fd20747c6ef60b4baf3
```

The existing independent [K=32 vectors](fixtures/pulsehash_v1_1_k32_d8.json)
pin chain and genesis; the config digest comes from the same existing
k-boundary/v1 recipe (base config-study/v1 for K=32, approved D=8 digest,
Q64 byte 64, parent limit byte 8). Only the exact study label and timestamp
are accepted. These are **not** public launch inputs, not the separate K=3
mixed spend-history identity, and not a production config schema.
The final production configuration must bind GD-08 settlement, body limits,
D9 authorization, and all other consensus rules. #1829 covers the separate
dual-signature startup-pin boundary; do not extend or replace it here.

## Dependencies in cutover order

| Area | Current dependency | Required replacement before retiring old path |
| --- | --- | --- |
| Startup selection | `apps/pulsedagd/src/startup_protocol.rs`: absent mode defaults to Legacy, GhostdagV1 builds activated-v2 identity and P2P capabilities | Explicit locally authenticated complete native identity; no missing-config fallback; deny unknown, legacy and v2 modes in release path |
| Configuration | `apps/pulsedagd/src/config.rs`: dev/local/private/testnet/operator profiles select named legacy chain and runtime Legacy; env/CLI can override chain and consensus; single-node validation requires ghostdag_v1 | One typed native manifest; distinguish network/operator settings from canonical consensus parameters; fail closed on mismatched chain, config and identity |
| Genesis | `genesis::init_chain_state`, `genesis_v2::init_chain_state_v2` and seconds-based `genesis_v3::init_chain_state_v3` are not native nanosecond state | Use `dormant_native_genesis_envelope_v3_ns` and its freeze verifier, then initialize the actual native accepted state with zero issuance; no predecessor migration |
| Restore/rebuild | `main.rs`: Storage::open then sidecar guard, activated-v2 snapshot or legacy genesis/replay; generic snapshot import/export remains | Bind local native identity before opening; distinguish empty store from malformed or foreign store; reopen only authenticated native generation, verify bodies/order/roots/reserves and replay; never rebuild through legacy |
| Runtime | `main.rs`: legacy/v2 ChainState, mempool, P2P capabilities, fast sync, RPC/mining | Connect the single validated native accepted writer and versioned P2P/RPC/miner/wallet once those separate candidates pass; no second writer |
| Release | Historical operator templates, release and snapshot scripts still refer to old startup modes | Replace all current deployment/config/replay entry points and tests together; retire old runtime branches only once native substitutes have exact-head successful CI and review |

The existing post-open monetary sidecar refusal remains unchanged. Explicit
`native_v3` and `monetary_v3` runtime requests fail before storage.
All three offline identity/startup flags (`--check-native-v3-identity`,
`--check-pulsehash-startup`, `--check-pulsehash-rocksdb`) fail closed before
configuration in builds without the study feature, because the current runtime
CLI parser ignores unknown options. Mixed native identity/runtime arguments
fail closed. No public network
start, proof switch, signer trust, database migration, monetary writer or
miner integration is included.

## Regressions

```sh
cargo test --locked -p pulsedagd --features pulsehash-study --test native_v3_identity_check
cargo test --locked -p pulsedagd --no-default-features --test native_v3_identity_check
```

Require positive independent vector, foreign chain/genesis/config, changed
timestamp, malformed or public label, uppercase pin, missing arguments,
mixed runtime flags, feature-disabled refusal of all three offline flags and
pre-open runtime refusal.
Neither successful preflight nor candidate CI is a launch GO.

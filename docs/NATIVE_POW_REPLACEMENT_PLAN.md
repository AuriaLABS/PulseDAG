# Native PoW replacement — POW-01 (#1628)

**Decision:** remove KHeavyHash from first-network consensus. No live network exists; no hard fork, migration or dual-algorithm fallback. **Algorithm selection pending.** PulseHash is provisional naming only.

## Coordination

Claude is already working on algorithm design. Proposed division: Claude — candidate reference, cryptographic rationale and benchmarks; ChatGPT — dependency inventory, independent validation, integration and CI. Agree exact input/output, versioned algorithm identity, byte order, domain separation and genesis binding before canonical changes. Do not start a competing engine. Record all candidate PRs in #1628.

## Initial dependency inventory (baseline e0e669f4e5af555a15b3a024973647942fcab79e)

- Consensus: `crates/pulsedag-core/src/pow.rs`, `pow_native_kheavyhash.rs`, `pow_protocol.rs`, `pow_v3.rs`, `retarget_v3.rs`; native header verification, work weighting and GHOSTDAG call sites must be traced.
- Mining: CUDA `kheavyhash.cu` and `kheavyhash_launch.cu`, OpenCL `kheavyhash.cl`, `kheavyhash_matrix.cl`, shared header and host self-tests; CPU and template/RPC call sites require full inventory.
- Independent vectors: `docs/fixtures/native_v3_kheavyhash_vectors.json`, `scripts/native_v3_kheavyhash_oracle.py`, `scripts/native_v3_ghostdag_kheavyhash_bridge.py`, `.github/workflows/v3-dormant-kheavyhash-oracle.yml`.
- All other fixtures, identity/config/storage seals, daemon and miner code, docs and CI references must be inventoried; this list is a starting point, not exhaustive.

## Acceptance and migration order

1. Compare candidate constructions with security/economic rationale, CPU performance, verification cost at 500 ms cadence, GPU feasibility, memory and DoS, rented-hash/ASIC concentration and quantum search impact (PQ-13). No presumed winner or unreviewed cryptographic primitive.
2. Freeze one specification with bounded canonical chain-bound preimage, nonce, algorithm ID, noncircular genesis binding, digest byte order and full 256-bit target; reproduce independent vectors and negative cross-chain/old-work tests.
3. Integrate CPU mining and validation, deterministic retarget and checked work/blue-work semantics, GHOSTDAG and canonical replay; use exact new-PoW fixtures. No fallback to old work in public identities.
4. Bind genesis, storage seals, daemon, templates/RPC, miner and checkpoint/recovery evidence. Replace or retire old GPU implementations; physical GPU remains separately gated.
5. Regenerate tests and CI; preserve historical evidence but do not count old algorithm work as new proof. Add fuzz targets as applicable. Require exact-head Linux/Windows, deterministic monetary replay, independent review and offline recovery before separate GO.
6. Remove active old-engine paths only after native replacement and regression parity. No deployment, mining activation or contract activation.

The March 31, 2027 public-testnet objective is conditional and at risk until benchmark/integration re-estimate. Mainnet independently gated, contracts INACTIVE, monetary mining OFF.

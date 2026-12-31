# Native PoW replacement — POW-01 (#1628)

**Decision:** remove KHeavyHash from first-network consensus. No live network exists; no hard fork, migration or dual-algorithm fallback. **Owner selection 2026-12-16:** PulseHash matrix v1.1, Q64 work and D=8. Canonical integration and production identity remain pending.

The [PulseHash selection review](POW_PULSEHASH_SELECTION_REVIEW.md) ties the two experimental proof definitions to their identity vectors, difficulty measurements and native integration criteria.

The owner [approved activation of that profile](POW_PULSEHASH_SELECTION_REVIEW.md#activation-decision) on 2026-12-19. This supersedes earlier implementation-only wording for PulseHash. The runtime switch, technical review and network launch remain separate milestones. Keep the four study IDs reserved and reject legacy fallback.

## Native v3 default — 2026-12-30

`evaluate_v3_header_pow` and `verify_v3_header_pow` now check PulseHash v1.1 in
every build, with no study feature and no fallback. Parent-DAG verification,
retarget windows, candidate preflight, pre-nonce templates, P2P staging and both
restore records follow. KHeavyHash work is refused at all nine of those checks,
on any chain (`only_pulsehash_work_passes_and_dedicated_d8_identities_never_do`).

- The chain matrix is built once per locally configured chain ID and kept. A v3
  header carries no chain ID, so a peer cannot cause a rebuild. IDs outside the
  PulseHash profile (over 64 bytes or other characters) fail.
- The generic check compares against the bits that the header claims. The four
  reserved D=8 identities therefore still refuse it; they need the target that
  the D=8 rule derives.
- The fork fixture and the two derived from it were mined again by the
  independent Python oracle. The KHeavyHash vectors now only freeze v3 header
  bytes and serve as a negative control.

This starts no network and enables no mining. KHeavyHash remains the proof of
the v1/v2 node until the GD-08 node replaces it. Links below to older commits
describe the code before this change.

## Migration checkpoint — 2026-12-18

[#1752](https://github.com/AuriaLABS/PulseDAG/pull/1752) integrated explicit selected-proof header evaluation and verification, sharing the CPU-job digest path under the existing test/pulsehash-study gate. All 44 candidate workflows passed at `7279c0b88a98d59d36814eeec6574287b1d70dfb`; merged as `529873b66d8ceba85a91eb96ff2f8f5e1dfebd8d`. All 32 post-merge workflows subsequently passed. This does not switch legacy consensus callers or authorize monetary acceptance.

Integrated through `c32f6e1f39f71dd0103e1eb7cce3d75e22428ec4`, #1759 checks hybrid frames and #1764 recovers the signed D=8 suffix byte for byte after a process restart. #1766 and #1769 compare ordinary-spend accounting with the independent #1699 oracle and the Rust GD-08 replay at positions 16 and 32. #1770 derives pending reserves before the first maturity. See [the scoped evidence table](POW_PULSEHASH_SELECTION_REVIEW.md#hybrid-frame-decoding-and-signed-recovery-evidence--2026-12-18). Production enforcement of the approved red eligibility rule, general mature settlement, the authoritative state root and power-loss durability remain open.

[#1772](https://github.com/AuriaLABS/PulseDAG/pull/1772) merged at `b54c3f6aa14ce1fbfc92a5596e2e139bab09482e` (14/14 PR and 7/7 push workflows passed). Offline PulseHash identity, fork, mixed-study and vector-generator Python modules now share the neutral native-v3 SHA header serializer. The [isolated regeneration gate](https://github.com/AuriaLABS/PulseDAG/blob/b54c3f6aa14ce1fbfc92a5596e2e139bab09482e/.github/workflows/pow-pulsehash-candidate.yml) reproduces the pinned consensus and compact-target fixtures byte for byte without the KHeavyHash oracle. The separate historical negative control still recomputes KHeavyHash and checks the target distinction. This retires an offline dependency only; no active Rust proof, GPU kernel or mining API path is switched.

[#1771](https://github.com/AuriaLABS/PulseDAG/pull/1771) and [#1775](https://github.com/AuriaLABS/PulseDAG/pull/1775) integrated isolated claim-only writer races, process exits before/after synchronous commit, and a separate loopback HTTP miner with one winning receipt verified against a reopened RocksDB tip. [#1777](https://github.com/AuriaLABS/PulseDAG/pull/1777) extends the in-memory zero-issuance fork trial to economic positions 7,201/7,202: first maturity at 3,600 economic seconds and a signed spend in the next child under each historical red-policy clock. See [RocksDB replay and maturity evidence](POW_PULSEHASH_ROCKSDB_REPLAY.md).

The [GD-08 decision #1810](https://github.com/AuriaLABS/PulseDAG/pull/1810) approves selected/blue-only economic time and settlement (red bodies still require full validation). [#1792](https://github.com/AuriaLABS/PulseDAG/pull/1792) verifies a separate K=32 zero-issuance maturity/spend and RocksDB reopen study (45/45 PR workflows). [#1798](https://github.com/AuriaLABS/PulseDAG/pull/1798) issues two jobs from audited study state and the actual winning nonce in both K=3 and K=32 loopback profiles (46/46 PR workflows). [#1826](https://github.com/AuriaLABS/PulseDAG/pull/1826) binds the isolated maturity writer's validated transitions to the audited accepted base (24/24 PR workflows). None establishes the production monetary writer, general multiparent admission, actual power-loss durability or public mining.

Next integrate authenticated production proof/profile selection, complete hybrid GD-08 economic evaluation and verified-frame consumption within the serialized authoritative writer, then live RPC/miner validation and migration of remaining consumers. Keep #1628/#1466 open and all launch guards unchanged. See the [accepted-state contract](POW_PULSEHASH_SELECTION_REVIEW.md#accepted-state-boundary-implementation-contract).

## Where the mining protocol still uses KHeavyHash

At [the #1769 merge](https://github.com/AuriaLABS/PulseDAG/commit/91b7e930379c0938a201b0baa29873caedb4e0e9), the external mining API v3 and native `BlockHeaderV3` have different entry points. The active [template handler](https://github.com/AuriaLABS/PulseDAG/blob/91b7e930379c0938a201b0baa29873caedb4e0e9/crates/pulsedag-rpc/src/handlers/mining_template_v3.rs#L222) and [submission handler](https://github.com/AuriaLABS/PulseDAG/blob/91b7e930379c0938a201b0baa29873caedb4e0e9/crates/pulsedag-rpc/src/handlers/mining_submit_v3.rs#L617) delegate to older protocol paths. The [identity resolver](https://github.com/AuriaLABS/PulseDAG/blob/91b7e930379c0938a201b0baa29873caedb4e0e9/crates/pulsedag-core/src/pow_protocol.rs#L36) admits legacy v1 and activated v2 tuples. The [native verifier](https://github.com/AuriaLABS/PulseDAG/blob/91b7e930379c0938a201b0baa29873caedb4e0e9/crates/pulsedag-core/src/pow_v3.rs#L57) also delegates to the existing canonical engine.

The [CPU worker](https://github.com/AuriaLABS/PulseDAG/blob/91b7e930379c0938a201b0baa29873caedb4e0e9/apps/pulsedag-miner/src/protocol_backend.rs#L224) prepares KHeavyHash. The [PulseHash worker](https://github.com/AuriaLABS/PulseDAG/blob/91b7e930379c0938a201b0baa29873caedb4e0e9/apps/pulsedag-miner/src/protocol_backend.rs#L309) requires the study feature. [CUDA](https://github.com/AuriaLABS/PulseDAG/blob/91b7e930379c0938a201b0baa29873caedb4e0e9/apps/pulsedag-miner/src/cuda_backend.rs#L145) and [OpenCL](https://github.com/AuriaLABS/PulseDAG/blob/91b7e930379c0938a201b0baa29873caedb4e0e9/apps/pulsedag-miner/src/opencl_backend.rs#L53) still invoke KHeavyHash kernels. Retire or replace those paths for the new protocol. CPU evidence alone cannot establish GPU equivalence.

The live handoff requires a locally authenticated profile, an accepted generation and a server-retained job. Revalidate that job against the same base as the monetary transition under the writer lock. Publish the new job only after durable commit. The full dependency inventory remains open in [#1628](https://github.com/AuriaLABS/PulseDAG/issues/1628).

## Coordination

Claude is already working on algorithm design. Proposed division: Claude — candidate reference, cryptographic rationale and benchmarks; ChatGPT — dependency inventory, independent validation, integration and CI. Agree exact input/output, versioned algorithm identity, byte order, domain separation and genesis binding before canonical changes. Do not start a competing engine. Record all candidate PRs in #1628.

## Initial dependency inventory (baseline e0e669f4e5af555a15b3a024973647942fcab79e)

- Consensus: `crates/pulsedag-core/src/pow.rs`, `pow_native_kheavyhash.rs`, `pow_protocol.rs`, `pow_v3.rs`, `retarget_v3.rs`; native header verification, work weighting and GHOSTDAG call sites must be traced.
- Mining: CUDA `kheavyhash.cu` and `kheavyhash_launch.cu`, OpenCL `kheavyhash.cl`, `kheavyhash_matrix.cl`, shared header and host self-tests; CPU and template/RPC call sites require full inventory.
- Independent vectors: `docs/fixtures/native_v3_kheavyhash_vectors.json`, `scripts/native_v3_kheavyhash_oracle.py`, `scripts/native_v3_ghostdag_kheavyhash_bridge.py`, the original `v3-dormant-kheavyhash-oracle.yml` workflow. Its proposed replacement is [the shared PoW and header oracle workflow](../.github/workflows/consensus-pow-oracles.yml), retaining the historical rejection proof.
- All other fixtures, identity/config/storage seals, daemon and miner code, docs and CI references must be inventoried; this list is a starting point, not exhaustive.

## Acceptance and migration order

1. Compare candidate constructions with security/economic rationale, CPU performance, verification cost at 500 ms cadence, GPU feasibility, memory and DoS, rented-hash/ASIC concentration and quantum search impact (PQ-13). No presumed winner or unreviewed cryptographic primitive.
2. Freeze one specification with bounded canonical chain-bound preimage, nonce, algorithm ID, noncircular genesis binding, digest byte order and full 256-bit target; reproduce independent vectors and negative cross-chain/old-work tests.
3. Integrate CPU mining and validation, deterministic retarget and checked work/blue-work semantics, GHOSTDAG and canonical replay; use exact new-PoW fixtures. No fallback to old work in public identities.
4. Bind genesis, storage seals, daemon, templates/RPC, miner and checkpoint/recovery evidence. Replace or retire old GPU implementations; physical GPU remains separately gated.
5. Regenerate tests and CI; preserve historical evidence but do not count old algorithm work as new proof. Add fuzz targets as applicable. Require exact-head Linux/Windows, deterministic monetary replay, independent review and offline recovery before separate GO.
6. Remove active old-engine paths only after native replacement and regression parity. No deployment, mining activation or contract activation.

The March 31, 2027 public-testnet objective is conditional and at risk until benchmark/integration re-estimate. Mainnet independently gated, contracts INACTIVE, monetary mining OFF.

## POW-01 evaluation protocol — 2026-12-05

**Historical initial research scope.** Later integrated offline studies include
opt-in daemon, miner, wallet and RPC adapters, as recorded in the
[selection review](POW_PULSEHASH_SELECTION_REVIEW.md). These do not authorize
canonical runtime wiring, public service activation or release configuration.
Canonical runtime integration remains pending. Keep both launch gates NO-GO, monetary mining OFF and contracts
INACTIVE. Preserve Claude's work; hypotheses below are comparison categories, not an
instruction to replace an existing design or a claim that either is secure.

### Handoff: one candidate and named comparison controls

Owner decision 2026-12-05 (see #1629 discussion and #1628): prioritize very cheap
verification and low energy per hash. ASIC resistance and CPU fairness are not
selection objectives; the proposed memory/bandwidth-hard Candidate B is not
pursued. Candidate A is dormant PulseHash v1.1 (#1631), not selected or approved.
Compare A with exact native KHeavyHash, RandomX v1.2.3 as a historical control,
and a simple domain-separated TurboSHAKE control requested during joint review.
No new primitive or claim of improved security, energy efficiency or ASIC
resistance is established by component timing or originality alone.

Claude leads design/reference and benchmarks; ChatGPT independently checks
vectors, adversarial behavior and integration. Preserve a single candidate
specification and require owner decision after reproducible evidence.

Candidate submission checklist:

- State the improvement sought, expected bottleneck and what outcome would falsify
  the claim. Document canonical input, nonce, digest/byte order and target comparison,
  chain binding, published resource bounds and setup/reuse assumptions.
- Include golden vectors from a second implementation, not just generated by the
  candidate, and cross-check at least x86-64 and ARM64. Cover valid work, target
  boundary, mutated nonce/header/parent order, other chain and old-work rejection.
  Distinguish algorithm vectors from consensus vectors; mark missing cases explicitly.
- Identify hard bounds on per-job and per-header memory and work, setup or rotation,
  batch/concurrent verification, and fallback behavior. Describe simplifications an
  optimized miner could exploit (precompute, cache/share work, batch or trade memory
  for compute). An optimization must not change accepted work.

### Comparative measurement

1. Freeze the corpus, measurement commands, machine classes and acceptance budgets
   before scoring. Use fixed seeds and native-header scenarios (steady nonce search,
   frequent header/parent changes, cold verification, warm valid and invalid work,
   and concurrent header arrivals during catch-up). Publish distinct adapter inputs
   per algorithm, with identical work *scenario*, not assumed identical digest
   throughput or economic security. Check outputs against vectors before timing.
2. On the same hosts run randomized paired batches: one ordinary x86 CPU, one
   ordinary ARM CPU, and a discrete GPU where both relevant implementations are
   actually available. Hold host, compiler/build, thread count, power mode and
   cooling constant within each block. Pin exact source and toolchain, map CPU AES
   flags/JIT/large pages, include warm-up, at least five measured repeats, and retain
   raw output. Measure both one-thread and attainable sustained CPU throughput.
3. **Node:** report initialization time and memory separately, end-to-end cold and
   warm verification p50/p95/p99, valid and invalid, at the single-header cadence and
   during sustained catch-up bursts. Include throughput, CPU utilization and peak
   RSS. Freeze a verification budget using the full node at the 500 ms target,
   including headroom for networking, replay and bursts. A per-hash mean is not a
   p99 or an end-to-end node result.
4. **Miner:** report hashes/s per fixed job, throughput with template changes, peak
   RSS/VRAM, total watts and incremental joules/hash where directly metered, plus
   GPU/CPU throughput and hashes per joule ratios (only for equivalent implementations
   of the same candidate). Record rent/cost assumptions separately. Cross-algorithm
   hashes/s are not an apples-to-apples security score. Unknown metrics remain ND;
   a slow GPU port or absent hardware is not evidence of resistance to ASICs.
5. For each row archive: candidate + source SHA, corpus SHA, operating system,
   configuration, hardware, repeat/seed, setup_ms, hashes/s, peak memory, joules/hash,
   verify p50/p95/p99, output/vector status, and raw logs. Independent reviewer checks
   exact SHA, vectors, scope of optimization, resource bounds, and cost-model claims.
6. **Decision rule:** disqualify nondeterminism, incorrect target/domain behavior,
   unbounded node cost or failure to meet the agreed node budget. Among those that
   pass, require a measured improvement over a named relevant control for at least
   one project objective, with material regressions reported. If none meets this or the required internal cross-review has unresolved
   findings, report "no candidate selected" on the December 18 checkpoint and
   re-estimate the conditional testnet date. Written owner approval
   is needed before freezing the canonical specification. No public KHeavyHash fallback.

### First verified evidence (not a head-to-head performance result)

- PulseDAG base `e0e669f4e5af555a15b3a024973647942fcab79e`: exact tracked
  text/path scan matched 138 unique files (55 crates, 30 docs, 19 apps, 15
  workflows/other .github files, 14 scripts, 2 tools, 2 fixtures, 1 README).
  This is a reproducible text inventory, not a count of active call sites:
  `git grep -l -Ei 'kheavyhash|k_heavy_hash|k-heavy-hash' | wc -l`.
  Prioritize tracing the native validator, CPU job builder and storage/RPC identity.
- KHeavyHash independent oracle passed seven full vectors and raw-byte tamper
  rejections in both default and optimized Python:
  `python3 [-O] scripts/native_v3_kheavyhash_oracle.py --self-test docs/fixtures/native_v3_kheavyhash_vectors.json`
  (run once with `-O`, once without). This is correctness evidence, not canonical Rust
  performance. Start the canonical performance control with `scripts/pow-bench.sh`
  and identify which existing measurements cover native v3 versus older paths.
- RandomX `12f2c2ffe2108d6cf54c391fee33c8bc3646cdab` built in Release on Linux
  x86-64 (AMD EPYC 9V74 cloud host, GCC 14.2.0); upstream `randomx-tests` passed.
  Build with `cmake -S . -B build -DCMAKE_BUILD_TYPE=Release` then
  `cmake --build build --target randomx-benchmark randomx-tests -j4`.
  Use `build/randomx-benchmark --verify --jit --secure --threads 1 --init 1 --nonces 1500 --seed 0 --noBatch`
  as a component-level starting point. Seed 0 completed 1,500 nonces, reporting
  **23.6552 ms/hash mean** and **0.743204 s** initialization on this shared host.
  This is a preliminary run, not a p99, dedicated-host benchmark or acceptance claim.
  Use `--mine` for the separate mining case,
  and adapt the main harness for per-header latencies and whole-node measurement.
- Historical initial search found neither candidate; superseded by dormant
  #1631 (PulseHash v1.1). At exact `2b3c6298480730a3b8dfa15c619a890ab06c69c9`,
  38/38 workflows passed. Independent vector agreement is partial evidence,
  not approval. The quantized matrix's inner collisions documented in
  [joint review](https://github.com/AuriaLABS/PulseDAG/pull/1631#issuecomment-7457075526)
  require assessment and comparison with a simpler control. No full PoW
  collision or exploit has been established. Cross-platform, full-node,
  GPU/energy and independent cryptographic review remain pending. The
  historical KHeavyHash oracle tracker #1320 is retired; its unresolved
  review of the selected replacement and trusted ancestry boundary remains
  explicitly tracked in #1628/#1466. No algorithm selection or activation.

## Review timing and current handoff

The owner's 2026-12-08 directive in [#1628](https://github.com/AuriaLABS/PulseDAG/issues/1628)
defers external PoW review and outreach until the authorized public-testnet
phase. Before then, require internal ChatGPT/Claude evaluation, independently
reproduced vectors, exact-head CI and closure of blocking findings. Do not
represent this as human audit or joint approval when only one agent reviewed.
Outstanding external PoW findings must be resolved before mainnet approval.
This clarifies review timing; it does not waive security findings or grant GO.
The separate 2026-12-16 owner decision selects matrix v1.1 / Q64 / D=8. Any conflicting launch-gate text must be explicitly
reconciled in #781 before authorization. The separately revised PQ-12 policy
does not silently waive POW-01 requirements.

The [accepted-state implementation contract](POW_PULSEHASH_SELECTION_REVIEW.md#accepted-state-boundary-implementation-contract)
separates the integrated offline header/job and writer-safety evidence from the
remaining complete monetary transition, atomic commit and live RPC work.

# PQ-12 cryptographic/security review — dossier (#1601)

**Purpose:** support the internal PQC-specific cryptographic/security review of PulseDAG's hybrid
post-quantum authorization. This document is written by the implementer (Claude) and
**is not a review**: it describes what exists, why, and where reviewers should look
hardest. PQ-12 stays open until internal review evidence is recorded and launch-blocking findings are
resolved and re-tested on the exact candidate. Public testnet and mainnet remain NO-GO, monetary mining OFF, contracts
INACTIVE; all v3 paths below are dormant.

Owner direction (2026-12-08, #1601/#1628/#1047): ChatGPT, Claude and Codex
perform the internal technical/security audit under owner supervision. This
is not an organizationally independent external review or certification.
Owner decision (2026-12-11, #1601): independent external human audit/sign-off or
certification is no longer a mandatory PQ-12 or launch prerequisite. The internal
review, findings, fixes, cross-review and exact-snapshot revalidation remain required;
explicitly record the residual risk of no external independent audit in release evidence.
External review is optional. This change does not waive other security, consensus,
PoW or release gates or imply audit completion.

## 0. Review snapshot

Reviewers review one exact snapshot. This section is updated at hand-off; findings
cite it.

| Item | Value |
|---|---|
| Commit (`main`) | `9fa894f59ec6fc4defbbb8ed70b569de5022d12e` |
| Tree | `9bcc11c266df43805e4dc8e3adf108e835f67b47` |
| `Cargo.lock` SHA-256 | `766c6de374e0c9007477d29612fbfbab999912a16c6758b2106c15c60d17361a` |
| Toolchain | `rust-toolchain.toml`: Rust `1.91.0`, profile `minimal` |
| CI targets | `x86_64-unknown-linux-gnu` (ubuntu-24.04), `x86_64-pc-windows-msvc` (windows-latest) |

This is the initial internal audit baseline after #1667 and #1669, not a
release candidate or final external hand-off. The lockfile blob is unchanged
from the historical snapshot (`c3bed27e9e94419c09639327fa8e240473ede8c3`).
The dossier-refresh commit deliberately names an earlier integrated commit
rather than itself. Refresh after relevant code changes; do not mix findings
across snapshots.

**Refreshing and checking.** `python3 -I scripts/pq12_review_snapshot.py --rev <commit>`
prints this table for any commit. At hand-off, paste it and confirm with
`--rev <commit> --check --require-snapshot`. On every change, the workflow
`pq12-dossier-consistency` checks that the recorded snapshot describes its own commit
exactly (including the toolchain row), that every vector hash, file, test, script,
fuzz target and workflow this dossier cites still exists at `HEAD`, and that the cited
set equals the versioned manifest `scripts/pq12_dossier_manifest.json` (no row may be
dropped or duplicated without changing the manifest in the same commit). It reads git
objects only and builds nothing; it proves citation consistency, not that a test ran
or that the code is correct.

## 1. Scope

In scope (on `main`):

| Area | Files |
|---|---|
| ML-DSA-65 wrapper (FIPS 204) | `crates/pulsedag-core/src/ml_dsa_65.rs` |
| Hybrid AND primitive | `crates/pulsedag-core/src/hybrid_authorization.rs` |
| Envelopes and `pulseq1` addresses | `crates/pulsedag-core/src/pqc.rs`, `bech32m.rs` |
| v3 transaction codec, identities, signed message | `crates/pulsedag-core/src/tx_v3_bin.rs`, `tx_v3.rs` |
| Reward claim record | `crates/pulsedag-core/src/tx_v3_bin.rs`, `reward_settlement_v3.rs` |
| Witness root | `crates/pulsedag-core/src/block_envelope_v3.rs` |
| Dormant hybrid mempool | `crates/pulsedag-core/src/hybrid_mempool_v3.rs` |
| Hybrid checkpoint verifier | `crates/pulsedag-core/src/native_v3_checkpoint_external_signature.rs` |
| Signers (OS randomness) | `crates/pulsedag-crypto/src/tx_signing_v3.rs`, `hybrid_message_signing.rs` |
| Wallet derivation, signing, backup receipt v2 | `crates/pulsedag-wallet/src/hybrid.rs`, `hybrid_signing.rs`, `hybrid_backup_verification.rs` |

Out of scope: the proof-of-work function, GHOSTDAG ordering, P2P transport, storage,
the legacy `pulse1` Ed25519 path, smart contracts.

**Layers, kept distinct.** Not every signature check applies UTXO rules, and none of
these paths has authority on a live network:

| Layer | What it checks | What it does not check |
|---|---|---|
| `verify_hybrid` (primitive) | both signatures over given bytes and keys | message construction, ownership, value |
| `verify_transaction_authorization_v3` | D9 message, per-input hybrid signature, structure | UTXO ownership, value, eligibility, resources |
| `validate_/apply_dormant_hybrid_utxo_spend_v3` | ownership by address commitment, value, eligibility set, atomic apply | DAG finality, maturity, durable state (caller obligations) |
| Witness root and body budget | identities, record sizes and counts | signatures |
| Dormant hybrid mempool | stable txid, bounded verified variants, conflicts, attempted authorization charging and eligible-record revalidation | authenticated view/epoch authority, historical txid uniqueness, ingress and heap bounds, live relay |
| Checkpoint verifier (PQ-08) | hybrid signature against externally pinned keys | consensus; a valid signature establishes nothing by itself |

All of them are dormant: test-only or offline, not wired into admission, relay,
mining or storage.

## 2. Construction in one page

- **Keys.** A hybrid key is an Ed25519 key and an ML-DSA-65 key. The public envelope
  is `pqc1:<ed25519 hex>:<ml-dsa-65 hex>`; the signature envelope has the same shape.
- **Address.** `pulseq1…` Bech32m (HRP `pulseq`, version 0) of
  `SHA3-256("PulseDAG:pq-address:v1" ‖ u32le(32) ‖ ed_pk ‖ u32le(1952) ‖ ml_pk)`.
- **Signed message (D9).** For every input of a transaction:
  `u32le(32) ‖ "PulseDAG:tx-sig:v3:bin1:sha3-512" ‖ SHA3-512(P)` (100 bytes), where
  `P` is the D8 unsigned identity preimage
  `u32le(28) ‖ "PulseDAG:unsigned-tx:v3:bin1" ‖ u32le(len) ‖ chain_id ‖ genesis_hash ‖ fields`.
  It binds chain id and genesis, every input's outpoint and full public key, every
  output, fee and nonce; it excludes all signatures.
- **Identities.** `txid = SHA-256(P)` (stable across re-signing);
  `wtxid = SHA-256(lp("PulseDAG:tx:v3:bin1") ‖ binding ‖ wire)`.
- **Verification (AND).** Ed25519 `verify_strict` first; on success, ML-DSA-65 pure
  external verification with an **empty** FIPS 204 context. Both must pass. In the
  dormant spend path, ownership (address commitment of the input key) and value are
  checked before any signature (see the layers in section 1).
- **Signing.** Hedged ML-DSA-65 with 32 fresh OS-RNG bytes per signature (refused if
  the RNG fails), RFC 8032 Ed25519, and sign-then-verify before returning.

## 3. Decisions and rationale

| Id | Decision | Where |
|---|---|---|
| D1 | Pure ML-DSA-65, empty FIPS context; the domain lives inside the message. Keeps backends without context support (aws-lc-rs) interchangeable. | `hybrid_authorization.rs` |
| D2 | `ChainBindingV3` = chain id (1..64 bytes) + non-zero 32-byte genesis hash. | `tx_v3.rs` |
| D3 | Version bound in the signed bytes; revised by D8: first field of the wire, and in the identity preimage after `lp(domain) ‖ lp(chain_id) ‖ genesis_hash`. | `tx_v3_bin.rs` |
| D4 | txid over unsigned bytes, wtxid over signed wire. | `tx_v3_bin.rs` |
| D5 | Canonical signature bytes; superseded by D8 for consensus bytes. Still current: Ed25519 `verify_strict`, ML-DSA hint canonicity, AND only. | `hybrid_authorization.rs`, `tx_v3_bin.rs` |
| D6 | Ed25519 checked first, ML-DSA skipped on failure (cost bound; inputs are public). | `hybrid_authorization.rs` |
| D7 | Carriage and mempool bytes; revised: D8 wire, mempool keyed by stable txid with witness variants (**dormant index implemented; live admission open**). | `hybrid_mempool_v3.rs` (#1667) |
| D8 | Single tagged binary codec (`bin1`), exact-length decoding, fixed record sizes. | `tx_v3_bin.rs` |
| §2.1 | Reward claim as a separate fixed 65-byte record with its own domain; the spend parser never accepts it. | `tx_v3_bin.rs` |
| D9 | Sign a fixed 100-byte digest message instead of the preimage (removes quadratic hashing). | `tx_v3_bin.rs`, `tx_v3.rs` |
| W1 | Hybrid keys only from seed keystores (v2); no ML-DSA secret stored. | `wallet/src/hybrid.rs` |
| W2/W4 | Ed25519 by SLIP-0010; ML-DSA seed `xi` from an **independent** hardened HMAC-SHA512 chain (label `"PulseDAG ml-dsa-65 seed v1"`), then `KeyGen_internal(xi)`. Path version `2'`. | `wallet/src/hybrid.rs` |
| W3 | Hedged ML-DSA-65 with OS randomness, refused on RNG failure; sign-then-verify; no API signs arbitrary bytes. | `tx_signing_v3.rs`, `hybrid_signing.rs` |
| W5 | Backup receipt v2: hybrid signature under a closed, non-transaction domain. | `hybrid_message_signing.rs` |
| W6 | `pulseq1` Bech32m addresses with a full 256-bit commitment. | `pqc.rs`, `bech32m.rs` |
| W7 | Keystore metadata; implemented as watch-only manifest version 2. | `wallet/src/watch_only.rs` |

Current status of every decision: `docs/PQ_DECISIONS.md` (#1662). Full rationale, as
history, at immutable commits: PQ-04 `e365462a36607a167e4aefb06eb4758f1fa0a05b`
(#1608) and PQ-05 `b3e75554c4af79f421b75e194d2f1c2398dbae13` (#1609).

## 4. Domain separation

Every signed or hashed message starts with its own length-prefixed tag, **except** the
address commitment, which hashes the raw tag `PulseDAG:pq-address:v1` without a
length prefix (it is never signed):

| Use | Framing and tag | First bytes |
|---|---|---|
| Transaction signature (D9) | `u32le` + `PulseDAG:tx-sig:v3:bin1:sha3-512` | `20 00 00 00` |
| Identity preimage (txid) | `u32le` + `PulseDAG:unsigned-tx:v3:bin1` | `1c 00 00 00` |
| wtxid | `u32le` + `PulseDAG:tx:v3:bin1` | `13 00 00 00` |
| Reward claim id | `u32le` + `PulseDAG:reward-claim:v3:bin1` | `1d 00 00 00` |
| Backup receipt v2 | `u32be` + `PulseDAG:wallet-backup-verification:v2` | `00 00 00 26` |
| Hybrid checkpoint | `u64le` + `PulseDAG:checkpoint:native-v3:hybrid:v1` | `27 00 00 00 00 00 00 00` |
| Address commitment | raw `PulseDAG:pq-address:v1` under SHA3-256 | — |

Tests assert that the receipt domain cannot produce a transaction signature and vice
versa (`hybrid_message_signing.rs`).

## 5. Dependencies (pinned)

`fips204 = "=0.5.1"` (features `ml-dsa-65`, no defaults), `ed25519-dalek = "=3.0.0"`,
`sha2 0.10`, `sha3 0.10`, `zeroize 1.8`; signers use `rand = "=0.10.1"` (`SysRng`).
`fips204` is a pure-Rust implementation and is **not** a FIPS 140-validated module.

RustSec lists versions before 0.5.1 under [RUSTSEC-2026-0682](https://rustsec.org/advisories/RUSTSEC-2026-0682.html).
Use fresh exact-revision ACVP, hybrid signature and dependency-audit evidence
when reviewing the updated pin.

## 6. Evidence and how to reproduce

Run everything with the pinned toolchain and `--locked` from the snapshot of
section 0.

| Evidence | Command |
|---|---|
| NIST ACVP keyGen, sigGen, sigVer (external pure) | `cargo test --locked -p pulsedag-crypto --test ml_dsa_65_acvp` |
| Wycheproof ML-DSA-65 verify and sign-from-seed | `cargo test --locked -p pulsedag-crypto --test ml_dsa_65_wycheproof` |
| D8 wire, txid, wtxid golden | `cargo test --locked -p pulsedag-core --lib -- --exact tx_v3_bin::tests::golden_d8_vector` |
| D9 signed-message golden | `cargo test --locked -p pulsedag-core --lib -- --exact tx_v3_bin::tests::golden_d9_signature_message` and `python3 -I scripts/pq04_d9_signature_message_golden.py` |
| Witness-root golden | `cargo test --locked -p pulsedag-core --lib -- --exact block_envelope_v3::tests::hybrid_witness_root_matches_independent_golden` and `python3 -I scripts/pq04_witness_root_golden.py` |
| Hybrid AND negatives (downgrade, weak key, context, malformed) | `cargo test --locked -p pulsedag-core --lib hybrid_authorization::tests` |
| Old-domain, cross-chain, cross-genesis, UTXO rejection | `cargo test --locked -p pulsedag-core --lib tx_v3::tests` |
| Receipt and transaction domain separation | `cargo test --locked -p pulsedag-crypto --lib hybrid_message_signing` |
| Stable txid recomputation | `cargo test --locked -p pulsedag-core --lib -- --exact hybrid_mempool_v3::tests::hybrid_mempool_keys_by_recomputed_stable_txid` |
| Mempool regression 2 | `cargo test --locked -p pulsedag-core --lib -- --exact hybrid_mempool_v3::tests::hybrid_mempool_records_witness_variants_without_replacement` |
| Mempool regression 3 | `cargo test --locked -p pulsedag-core --lib -- --exact hybrid_mempool_v3::tests::hybrid_mempool_charges_and_forgets_invalid_witness_variants` |
| Mempool regression 4 | `cargo test --locked -p pulsedag-core --lib -- --exact hybrid_mempool_v3::tests::hybrid_mempool_rejects_conflicts_and_capacity_before_verification` |
| Mempool regression 5 | `cargo test --locked -p pulsedag-core --lib -- --exact hybrid_mempool_v3::tests::hybrid_mempool_requires_budget_before_verification` |
| Mempool regression 6 | `cargo test --locked -p pulsedag-core --lib -- --exact hybrid_mempool_v3::tests::hybrid_mempool_rejects_reward_records_foreign_bindings_and_bad_spends` |
| Mempool regression 7 | `cargo test --locked -p pulsedag-core --lib -- --exact hybrid_mempool_v3::tests::hybrid_mempool_removes_block_spends_and_conflicts` |
| Mempool regression 8 | `cargo test --locked -p pulsedag-core --lib -- --exact hybrid_mempool_v3::tests::hybrid_mempool_revalidation_drops_stale_entries_and_gates_stale_epochs` |
| Mempool regression 9 | `cargo test --locked -p pulsedag-core --lib -- --exact hybrid_mempool_v3::tests::hybrid_mempool_limits_reject_zero_and_overflow_and_hold_exact_caps` |
| D8 decoder fuzzing | `fuzz/fuzz_targets/tx_v3_bin.rs` (cargo-fuzz) |
| Cost and linearity, Linux and Windows | workflow `pq10-hybrid-authorization-cost` |

Vector files (SHA-256 at the snapshot):

| File (`crates/pulsedag-crypto/tests/vectors/`) | SHA-256 |
|---|---|
| `ml_dsa_65_keygen.json` | `d893d6ca7b6ec4cbdb84706659cb161710f3051ed82b9cab81b57e1f50778195` |
| `ml_dsa_65_siggen_external_pure.json` | `1c2d56f3861907bee01075ea598b6b37bb530e88ddad391519715b614620a082` |
| `ml_dsa_65_sigver_external_pure.json` | `a0997ebc4e662eec6eea1d16ea3c3ea696785ddf4efbc1c5c4e4eec5b062be51` |
| `wycheproof_ml_dsa_65_sign_seed.json` | `398c165c0fbaeaf310f1761f1b47d566e9390215baa0ab22a5ab5b26541e2abd` |
| `wycheproof_ml_dsa_65_verify.json` | `8cb8ec16c9478ec0046bb3b57b94323dc408836c9b7af261c836ea4100a747f8` |

Historical CI runs on `d126f9db4c3dfbb6d3ba7e5d6d67fd33e87971ed` (push to `main`):

| Workflow | Run / jobs | Result |
|---|---|---|
| PQ-04 D9 / PQ-10 hybrid authorization cost | run `47805934956`, jobs `146583732179` (Linux), `146583732489` (Windows) | success |
| Native v3 hybrid UTXO spend (dormant) | run `47805935035`, job `146583731670` | success |
| PQ-02/03 ML-DSA-65 vectors and hybrid authorization | run `47805935304`, jobs `146583732606` (Windows), `146583733051` (Linux) | Linux and Windows success |

New integration evidence (not a fresh full audit of all components):

| Exact candidate / scope | Run / jobs | Result |
|---|---|---|
| #1667 `449033bdf46514bda18eebd38de44126051251e2` / stable-txid mempool | [47987794736](https://github.com/AuriaLABS/PulseDAG/actions/runs/47987794736), job 147212388801 | 9 named tests pass |
| #1669 `400c0050f9de8cc156d97b8de34735f6aa9c52ce` / mempool | [48049392511](https://github.com/AuriaLABS/PulseDAG/actions/runs/48049392511), job 147418855790 | 9 named tests pass |
| #1669 same candidate / citation integrity | [48049392440](https://github.com/AuriaLABS/PulseDAG/actions/runs/48049392440), job 147418855372 | 25 tamper and 11 lexer cases pass |
| Snapshot `9fa894f59ec6fc4defbbb8ed70b569de5022d12e` / citation integrity | [48057513480](https://github.com/AuriaLABS/PulseDAG/actions/runs/48057513480), job 147446745564 | success for historical dossier before refresh |

#1669 candidate and the snapshot have identical trees. These checks do not
replace rerunning the complete cryptographic suite at the final audit target.

**Not reproducible from the snapshot alone.** These were run by the authors outside
the repository and are reported, not shipped:

- ML-DSA-65 against the `ml-dsa` crate and aws-lc on the vector sets above
  (0 discrepancies; author: Claude);
- Bech32m against the `bech32` crate (0 discrepancies; author: Claude);
- 200,000 random D8 mutations (no panics, exact round trips; author: Claude);
- independent Python re-computations of the D8, D9, reward and witness-root vectors
  (author: ChatGPT, on the PRs).

They cover only the listed vectors and mutation strategies, were run by the same two
agents who wrote the code, and do not replace an independent implementation or review.

## 7. Known limitations and risks

1. **Constant time.** Verification is not claimed constant-time; it only handles
   public data. Signing relies on `fips204` and `ed25519-dalek` for side-channel
   behaviour; no independent timing analysis exists.
2. **Secret erasure.** Wrapper copies are zeroized, but Rust cannot guarantee erasure
   of by-value copies across the dependency boundary (`ml_dsa_65.rs` docs).
3. **Non-standard ML-DSA seed derivation.** `xi` comes from a PulseDAG-specific HMAC
   chain, not a standardized KDF. It is independent of Ed25519 material by design.
4. **Signature non-uniqueness.** Hedged ML-DSA signatures differ on every signing, so
   the wtxid of a re-signed transaction changes; the txid does not. The dormant mempool now keys by txid; live admission, relay and replay
   equivalence remain open.
5. **Resource limits are provisional** (PQ-10, #1655): 64 inputs and 256 outputs per
   transaction; per-block working values are not adopted parameters.
6. **Single implementation.** Consensus verification uses one ML-DSA implementation;
   a bug in `fips204` would be consensus-wide.
7. **Mempool trust and resources.** The caller must enforce an authenticated
   immutable eligible view, fresh epochs, historical stable-txid uniqueness,
   a single authoritative authorization budget, pre-decode ingress limits and
   a measured heap bound. Wire and metadata caps alone are insufficient.

## 8. Questions for reviewers

1. Is the D9 message (`domain ‖ SHA3-512(P)`) a sound replacement for signing `P`
   directly, for both Ed25519 and pure ML-DSA-65? Is a 512-bit digest the right size?
2. Is the empty FIPS 204 context with the domain inside the message (D1) acceptable,
   given that ML-DSA's own context would provide the same separation?
3. Does the AND construction with Ed25519-first early exit leak anything useful, or
   allow a mix-and-match between components of different signatures or keys?
4. Is `verify_strict` enough to rule out Ed25519 weak-key and malleability issues in
   this hybrid setting?
5. Is the independent HMAC-SHA512 tree plus `KeyGen_internal(xi)` an acceptable
   ML-DSA-65 key derivation? Should it follow a published hierarchical scheme?
6. Are the domain tags and framings in section 4 free of cross-protocol collisions,
   including the reward claim and the checkpoint signature?
7. Is the 256-bit SHA3-256 address commitment adequate against quantum preimage and
   collision search for this use?
8. Anything in the pinned `fips204` version, its use of the pure external interface,
   or its key and signature parsing that should block mainnet?

## 9. Findings checklist (for the reviewer)

One row per finding; the snapshot of section 0 is the reference.

| Id | Severity (critical / high / medium / low / info) | Component and file | Finding | Remediation PR | Revalidation evidence (commit, test or job) | Status |
|---|---|---|---|---|---|---|
| R-1 | | | | | | open |

A finding closes only when its remediation is on `main` and a reviewer confirms
reproducible revalidation evidence on the new snapshot. Record cross-review,
reviewer identity and any residual risk; external human sign-off is not required by PQ-12.

## 10. Not claimed

No completed independent external review has taken place. Internal AI-assisted
review is assigned and in progress, not an external audit or certification. No formal verification,
FIPS validation or side-channel evaluation exists. Nothing here activates a network, monetary mining or
contracts.

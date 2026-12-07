# PQ-12 external cryptographic review — dossier (#1601)

**Purpose:** prepare an independent, PQC-specific review of PulseDAG's hybrid
post-quantum authorization. This document is written by the implementer (Claude) and
**is not a review**: it describes what exists, why, and where reviewers should look
hardest. PQ-12 stays open until an independent reviewer reports and findings are
closed. Public testnet and mainnet remain NO-GO, monetary mining OFF, contracts
INACTIVE; all v3 paths below are dormant.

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
| Hybrid checkpoint verifier | `crates/pulsedag-core/src/native_v3_checkpoint_external_signature.rs` |
| Signers (OS randomness) | `crates/pulsedag-crypto/src/tx_signing_v3.rs`, `hybrid_message_signing.rs` |
| Wallet derivation, signing, backup receipt v2 | `crates/pulsedag-wallet/src/hybrid.rs`, `hybrid_signing.rs`, `hybrid_backup_verification.rs` |

Out of scope: the proof-of-work function, GHOSTDAG ordering, P2P transport, storage,
the legacy `pulse1` Ed25519 path, smart contracts.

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
  external verification with an **empty** FIPS 204 context. Both must pass. Ownership
  (address commitment of the input key) and value are checked before any signature.
- **Signing.** Hedged ML-DSA-65 with 32 fresh OS-RNG bytes per signature (refused if
  the RNG fails), RFC 8032 Ed25519, and sign-then-verify before returning.

## 3. Decisions and rationale

| Id | Decision | Where |
|---|---|---|
| D1 | Pure ML-DSA-65, empty FIPS context; the domain lives inside the message. Keeps backends without context support (aws-lc-rs) interchangeable. | `hybrid_authorization.rs` |
| D2 | `ChainBindingV3` = chain id (1..64 bytes) + non-zero 32-byte genesis hash. | `tx_v3.rs` |
| D4 | txid over unsigned bytes, wtxid over signed wire. | `tx_v3_bin.rs` |
| D6 | Ed25519 checked first, ML-DSA skipped on failure (cost bound; inputs are public). | `hybrid_authorization.rs` |
| D8 | Single tagged binary codec (`bin1`), exact-length decoding, fixed record sizes. | `tx_v3_bin.rs` |
| §2.1 | Reward claim as a separate fixed 65-byte record with its own domain; the spend parser never accepts it. | `tx_v3_bin.rs` |
| D9 | Sign a fixed 100-byte digest message instead of the preimage (removes quadratic hashing). | `tx_v3_bin.rs`, `tx_v3.rs` |
| W1/W2/W4 | Ed25519 by SLIP-0010; ML-DSA seed `xi` from an **independent** hardened HMAC-SHA512 chain (label `"PulseDAG ml-dsa-65 seed v1"`), then `KeyGen_internal(xi)`. Path version `2'`. | `wallet/src/hybrid.rs` |
| W5 | Backup receipt v2: hybrid signature under a closed, non-transaction domain. | `hybrid_message_signing.rs` |
| W6 | `pulseq1` Bech32m addresses with a full 256-bit commitment. | `pqc.rs`, `bech32m.rs` |

Full text of the decisions: `docs/PQ04_CANONICAL_V3_AUTHORIZATION.md` (#1608) and
`docs/PQ05_HYBRID_WALLET.md` (#1609).

## 4. Domain separation

Every signed or hashed message starts with its own length-prefixed tag:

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

`fips204 = "=0.5.0"` (features `ml-dsa-65`, no defaults), `ed25519-dalek = "=3.0.0"`,
`sha2 0.10`, `sha3 0.10`, `zeroize 1.8`; signers use `rand = "=0.10.1"` (`SysRng`).
`fips204` is a pure-Rust implementation and is **not** a FIPS 140-validated module.

## 6. Evidence and how to reproduce

| Evidence | Command or location |
|---|---|
| NIST ACVP keyGen, sigGen, sigVer (external pure) | `cargo test -p pulsedag-crypto --test ml_dsa_65_acvp` |
| Wycheproof ML-DSA-65 verify and sign-from-seed | `cargo test -p pulsedag-crypto --test ml_dsa_65_wycheproof` |
| D8 wire, txid, wtxid golden | `tx_v3_bin::tests::golden_d8_vector` |
| D9 signed-message golden (Python stdlib) | `python3 scripts/pq04_d9_signature_message_golden.py` |
| Witness-root golden (Python stdlib) | `python3 scripts/pq04_witness_root_golden.py` |
| Hybrid AND negatives (downgrade, weak key, context, malformed) | `hybrid_authorization::tests` |
| Old-domain, cross-chain, cross-genesis rejection | `tx_v3::tests` |
| Fuzzing of the D8 decoder | `fuzz/fuzz_targets/tx_v3_bin.rs` |
| Cost and linearity on Linux and Windows | workflow `pq10-hybrid-authorization-cost` |

Author-run comparisons not kept in the repository (re-runnable on request): ML-DSA-65
against the `ml-dsa` crate and aws-lc (0 discrepancies on the vectors above), Bech32m
against `bech32` (0 discrepancies), and 200,000 random D8 mutations (no panics, exact
round trips). Independent Python re-computations of the D8, D9, reward and witness
vectors were also done by a second author (ChatGPT) on the PRs.

## 7. Known limitations and risks

1. **Constant time.** Verification is not claimed constant-time; it only handles
   public data. Signing relies on `fips204` and `ed25519-dalek` for side-channel
   behaviour; no independent timing analysis exists.
2. **Secret erasure.** Wrapper copies are zeroized, but Rust cannot guarantee erasure
   of by-value copies across the dependency boundary (`ml_dsa_65.rs` docs).
3. **Non-standard ML-DSA seed derivation.** `xi` comes from a PulseDAG-specific HMAC
   chain, not a standardized KDF. It is independent of Ed25519 material by design.
4. **Signature non-uniqueness.** Hedged ML-DSA signatures differ on every signing, so
   the wtxid of a re-signed transaction changes; the txid does not. Relay and
   mempool must key by txid (§2.1 item 3, open).
5. **Resource limits are provisional** (PQ-10, #1655): 64 inputs and 256 outputs per
   transaction; per-block working values are not adopted parameters.
6. **Single implementation.** Consensus verification uses one ML-DSA implementation;
   a bug in `fips204` would be consensus-wide.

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
8. Anything in the `fips204 =0.5.0` version, its use of the pure external interface,
   or its key and signature parsing that should block mainnet?

## 9. Not claimed

No independent review has taken place. No formal verification, FIPS validation or
side-channel evaluation exists. Nothing here activates a network, monetary mining or
contracts.

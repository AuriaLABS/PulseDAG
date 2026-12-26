# PulseDAG first-network post-quantum cryptography

Status: **foundation / not consensus-activated**

This document defines the mandatory hybrid authorization target for the first public network (software release 1.0.0, protocol v3). No prior network exists, so there is no historical migration or public classical-only path. The current primitives are not active consensus verification. Tracking: [#1601](https://github.com/AuriaLABS/PulseDAG/issues/1601).

## Threat model

PulseDAG currently authorizes ordinary transaction inputs with Ed25519. A sufficiently capable fault-tolerant quantum computer running Shor's algorithm would break the discrete-log assumption behind Ed25519 once the relevant public key is available.

Generic quantum search also reduces the effective preimage security of an n-bit hash toward roughly n/2 bits. The legacy `pulse1` address path commits to only 160 bits of SHA-256 output. Post-quantum addresses therefore must not reuse that truncated commitment.

## Target authorization suite

The first post-quantum suite is hybrid:

- classical signature: Ed25519;
- post-quantum signature: ML-DSA-65, standardized by FIPS 204;
- authorization rule after activation: **both signatures MUST validate over the same chain-bound canonical signing message**;
- post-quantum address commitment: full SHA3-256 digest with domain separation;
- address prefix: `pulseq1`.

Retaining Ed25519 alongside ML-DSA-65 avoids making security depend exclusively on one new primitive while adopting a new primitive. The hybrid rule must be AND, never OR; accepting either signature would permit a downgrade to the weaker component.

## Canonical envelope v1

Until the transaction wire format gains native tagged byte fields, `TxInput.public_key` and `TxInput.signature` can carry a strict textual envelope.

Public key:

```text
pqc1:<ed25519-public-key-lowerhex>:<ml-dsa-65-public-key-lowerhex>
```

Exact raw component sizes:

- Ed25519 public key: 32 bytes;
- ML-DSA-65 public key: 1,952 bytes.

Signature:

```text
pqc1:<ed25519-signature-lowerhex>:<ml-dsa-65-signature-lowerhex>
```

Exact raw component sizes:

- Ed25519 signature: 64 bytes;
- ML-DSA-65 signature: 3,309 bytes.

Parsing is fail-closed. Unknown envelope versions, uppercase/non-canonical hex, missing components, extra components and wrong lengths are rejected.

## Post-quantum address v1

`pulseq1` commits to both public keys using the following domain-separated material:

```text
SHA3-256(
    "PulseDAG:pq-address:v1" ||
    le_u32(ed25519_len) || ed25519_public_key ||
    le_u32(ml_dsa_65_len) || ml_dsa_65_public_key
)
```

The full 256-bit digest is encoded with **Bech32m** (BIP-350): human-readable part `pulseq`, separator `1`, version symbol `0`, then the digest as 5-bit groups and a 6-character checksum, 66 lowercase characters in total. The checksum detects any error affecting up to four characters, so a mistyped address is rejected instead of naming another valid output. Decoding fails closed on uppercase, wrong human-readable part, unknown version, non-canonical padding, wrong length and Bech32 (non-m) checksums (PQ-05 W6, #1611).

The address commitment is intentionally separate from the legacy `pulse1` address derivation so a validator cannot accidentally apply Ed25519-only authorization to a post-quantum output.

## Rollout phases

### Phase 1 — existing crypto-agility foundation (not launch evidence)

- freeze the hybrid key/signature envelope;
- freeze exact component sizes;
- add strict encode/decode helpers;
- add `pulseq1` full-width address commitments;
- add fail-closed unit tests;
- make no consensus activation and add no new cryptographic dependency.

Prototype v1/v2 vectors may be retained as regressions; no legacy public admission obligation.

### Phase 2 — ML-DSA implementation and wallet support

- select a reviewed/audited FIPS 204 implementation suitable for consensus-critical use;
- pin the dependency and update `Cargo.lock` so `--locked` CI remains reproducible;
- add ML-DSA-65 key generation, signing and verification in `pulsedag-crypto`;
- store and zeroize post-quantum private material safely;
- extend wallet derivation/keystore formats with explicit versioning and backup/restore tests;
- ensure the same reviewed transaction bytes are supplied to both signing algorithms.

No in-house implementation of ML-DSA should be introduced.

### Phase 3 — transaction v3 consensus primitives

- introduce frozen chain-bound v3 signing and txid domains;
- verify the Ed25519 and ML-DSA-65 signatures with an AND rule;
- derive the spent output address through `pulseq1` for v3 inputs;
- reject algorithm/version downgrade and mixed malformed envelopes;
- add deterministic golden vectors and cross-chain replay tests;
- add transaction weight/fee rules accounting for large post-quantum keys and signatures.

The current hex envelope is substantially larger than raw cryptographic material. Freeze a canonical bounded tagged binary format before T0 (PQ-04). The hybrid key and signature total 5,357 raw bytes per input, excluding framing.

### Phase 4 — testnet protocol activation

- bind hybrid-only native v3 authorization to the exact first-network protocol identity and separate GO;
- exercise mempool, P2P relay, RPC, mining templates, replay and persistence under v3;
- require canonical `pulseq1` monetary outputs and rewards; reject classical-only spends and outputs;
- benchmark verification throughput, transaction propagation and block capacity;
- complete third-party cryptographic/security review before mainnet activation.

### Phase 5 — separate mainnet acceptance

Complete all T0 and T1/M0 requirements, internal PQC-specific cryptographic/security review with launch-blocking findings resolved and re-tested and residual risk documented (PQ-12; external independent human review optional), public testnet evidence and distinct #781 GO. No migration spends, classical-only fallback or historical balances.

## Consensus/security invariants

A production v3 implementation must preserve all of these invariants:

1. Both Ed25519 and ML-DSA-65 signatures authenticate the exact same chain-bound message.
2. Unknown algorithms, versions and malformed encodings fail closed.
3. There is no `classical OR post-quantum` fallback in a post-quantum authorization path.
4. `pulseq1` outputs cannot be spent through legacy `pulse1` address derivation.
5. Exact key/signature sizes are enforced before expensive verification work.
6. No legacy public transaction admission or migration; preserve applicable prototype regressions.
7. Post-quantum activation occurs only through an explicit protocol-version gate.
8. Transaction/block resource limits account for post-quantum bandwidth and CPU cost.
9. Private ML-DSA material is versioned, encrypted at rest and zeroized in memory where practical.
10. No claim of integral post-quantum resistance before applicable monetary, network, checkpoint and release evidence.

## First-network delivery gates

First-network PQC ([#1601](https://github.com/AuriaLABS/PulseDAG/issues/1601), PQ-01–PQ-14): mandatory Ed25519 AND ML-DSA-65 authorization from genesis, canonical binary encoding, wallet and coinbase `pulseq1`, native monetary replay, independently pinned hybrid checkpoints, bounded resource policy and local/CI five-daemon recovery with >=32 blocks and real hybrid transfers. PQ-01–08, PQ-10–11 are T0 blockers; PQ-09 (hybrid P2P), PQ-12 (mandatory internal PQC-specific security review; external human audit optional per 2026-12-11 owner decision), PQ-13 (quantum mining risk assessment for replacement PoW under #1628; initial assessment required at T0 selection), PQ-14 (release signatures) are pre-mainnet work. No historical migration or classical-only fallback. All checks require exact-candidate evidence; no launch or activation is authorized.

The full checklist and evidence requirements are tracked in #1601. The [rebaselined delivery calendar](ROADMAP_V1_0_0.md#rebaselined-first-network-delivery-targets--2026-12-04) targets public testnet on 2027-03-31 conditionally, with April contingency. Both public networks remain NO-GO, monetary mining OFF and contracts INACTIVE.

## Review checklist for activation PRs

- FIPS 204 implementation dependency pinned and security provenance documented;
- `Cargo.lock` committed and `cargo metadata --locked` passes;
- deterministic key/signature vectors and negative vectors included;
- signature malleability/canonical encoding behavior documented;
- chain-id replay protection covered by tests;
- wallet backup/recovery tested;
- P2P/RPC size limits updated;
- mempool fee/weight and DoS limits updated;
- verification benchmarks attached;
- PQ-12 internal cryptographic/security review completed before mainnet activation, with reproducible exact-candidate evidence, cross-review, launch-blocking findings resolved and re-tested, and explicit residual-risk disclosure; external independent human review is optional.

## Current reconciliation — 2026-12-17

The owner selected PulseHash matrix v1.1 / Q64 / D=8 on 2026-12-16. The [PQ-13 study](POW_PULSEHASH_PQ13_STUDY.md) addresses modeled search, concentration and retarget risks, not a proof of quantum-resistant mining. The mandatory Ed25519 AND ML-DSA-65 transaction authorization target is separate from mining PoW. #1746 integrates the fips204 0.5.1 security update; dependency refresh is not final PQ-12 acceptance. Complete exact-candidate internal technical review, remediation and residual-risk disclosure before mainnet in accordance with #1601. No other review or GO gate is waived.

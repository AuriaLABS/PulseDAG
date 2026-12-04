# PQ-04 canonical v3 hybrid authorization (proposal)

Status: **design direction D1-D7 chosen by owner delegation (2026-12-04, #1601) / not a protocol freeze / not consensus-activated**

These decisions guide implementation; the protocol freezes only after exact-candidate
review. D6 numeric limits remain open until measured (PQ-10 resource and fee policy).

Tracking: #1601 (PQ-04). Depends on PQ-02 (#1605) and PQ-03 (#1606).

This document proposes the decisions needed to freeze the bytes that a v3 hybrid
Ed25519 + ML-DSA-65 transaction signs, identifies, and carries. It starts from the
existing non-activating foundation in `crates/pulsedag-core/src/tx_v3.rs` and
`crates/pulsedag-core/src/pqc.rs` and changes only what is needed. Nothing here
activates v3 admission, mining, networking or contracts.

## 1. What already exists

`signing_message_v3(tx, chain_id)` returns `canonical_unsigned_transaction_bytes_v3`:

| Field | Encoding |
|---|---|
| domain `PulseDAG:unsigned-tx:v3:pqc1` | u32 LE length + bytes |
| `chain_id` (non-empty) | u32 LE length + UTF-8 |
| `version` (= 3) | u32 LE |
| input count | u32 LE |
| per input: outpoint, hybrid public-key envelope | canonical outpoint; u32 LE length + `pqc1:<ed25519 hex>:<ml-dsa-65 hex>` |
| output count, outputs | u32 LE; canonical outputs |
| `fee`, `nonce` | LE integers |

Properties already provided:

- one message for all inputs, covering **every input's full hybrid public key**,
  all outputs, fee and nonce;
- chain separation by `chain_id`;
- fail-closed envelope parsing: fixed lengths, lowercase hex only, exactly three
  components, version `pqc1`;
- `compute_txid_v3` = SHA-256 of the **signed** canonical bytes (includes signatures).

## 2. Proposed decisions

Each decision lists who must agree. "Consensus owner" means the agent or person
owning v3 consensus, mempool and P2P under the #1601 handoff.

### D1. FIPS 204 context: empty; domain stays inside the message

- ML-DSA-65 uses the **pure external interface with an empty context** (`ctx = ""`).
- Ed25519 uses RFC 8032 Ed25519 (no context) verified with `verify_strict`.
- Both sign the **identical** bytes `M = signing_message_v3(tx, binding)`. Domain
  separation comes from the length-prefixed domain tag at the start of `M`.

Rationale:

- `aws-lc-rs` 1.19.0 exposes no context parameter. A non-empty context would rule
  it out as a backend; an empty one keeps `fips204`, RustCrypto `ml-dsa` and AWS-LC
  interchangeable (0 disagreements across all vectors, see #1605).
- One domain mechanism for both components, instead of a message domain for
  Ed25519 and a FIPS context for ML-DSA.

Consequences:

- PQ-03 (#1606) drops its fixed context `PulseDAG:hybrid-auth:v1` and takes `M`
  as produced here.
- **Key-usage rule:** a v3 authorization key pair must only sign messages that
  begin with a PulseDAG v3 domain tag. Wallets (PQ-05) enforce this; there is no
  generic "sign arbitrary bytes" API for these keys.

Agree: owner, consensus owner.

### D2. Bind the genesis block hash, not only `chain_id`

Add a 32-byte `genesis_hash` immediately after `chain_id` in the unsigned bytes
(and in the signed bytes, for the txid/wtxid in D4).

Rationale: `chain_id` is a free-form string. Two networks, or a reset testnet,
can share it. Binding the genesis hash prevents replay between such networks.

Shape: replace the `chain_id: &str` argument by a small struct
`ChainBindingV3 { chain_id, genesis_hash: [u8; 32] }`. The domain tag is unchanged,
because v3 has never been active; golden vectors are regenerated.

Agree: consensus owner (the binding must come from node configuration).

### D3. Protocol version: already bound

`tx.version = 3` and the `pqc1` envelope version are inside `M`, and the domain
tag names `v3:pqc1`. No extra field is proposed.

### D4. Separate txid (identity) from wtxid (with signatures)

Today the txid covers signatures. Hedged ML-DSA signatures are randomized, so the
**signer can produce a different txid for the same spend** by re-signing. Third
parties cannot, since both components are strongly unforgeable when verified
strictly.

Proposal:

- `txid_v3` = SHA-256(unsigned canonical bytes) – stable identity for spends,
  wallets and dependency tracking;
- `wtxid_v3` = SHA-256(signed canonical bytes) – used for relay de-duplication and
  for the block's transaction commitment.

Agree: consensus owner (affects mempool, P2P relay and block commitments).

### D5. Canonical signature bytes

- Envelope remains `pqc1:<64-byte Ed25519 hex>:<3309-byte ML-DSA-65 hex>`,
  lowercase, fixed length, exactly three components (already enforced).
- Ed25519: `verify_strict` (rejects small-order keys and non-canonical `S`).
- ML-DSA-65: decoding must reject non-canonical and repeated hints
  (Wycheproof evidence in #1605).
- Authorization is **AND**. There is no Ed25519-only or ML-DSA-only path.

### D6. Bounds and verification order (DoS)

Raw authorization data per input is 32 + 1952 (keys) + 64 + 3309 (signatures)
= 5,357 bytes, about 10.7 KB as hex text. Proposed rules:

- **Structural checks before any cryptography:** version, binding, input and
  output counts, envelope lengths and hex form, total canonical size.
- **Order:** Ed25519 strict first (cheap), then ML-DSA-65; stop at the first
  failure. Order is public information, so early exit leaks nothing secret.
- **Limits to set from measurement, not guessed here:** maximum inputs per v3
  transaction, maximum canonical bytes per transaction, and a per-block budget of
  hybrid verifications. They come from the PQ-10 benchmarks on the slowest
  supported platform.

Agree: consensus owner.

### D7. Mempool and block bytes

- A v3 transaction is carried as `canonical_transaction_bytes_v3` (with D2).
- Mempool keys by `wtxid_v3`; conflict detection by spent outpoints.
- The block commitment and ordering rules belong to the consensus owner. This
  proposal only requires that they commit to `wtxid_v3`, so the authorization
  bytes are covered.

## 3. Test vectors to add when implementing

Golden:

- `signing_message_v3` bytes and SHA-256 for a fixed transaction and binding;
- `txid_v3` and `wtxid_v3` for the same transaction, with deterministic
  (zero-`rnd`) signatures.

Negative (must be rejected):

- wrong `chain_id`; wrong `genesis_hash`;
- valid Ed25519 + invalid ML-DSA; invalid Ed25519 + valid ML-DSA;
- weak Ed25519 key with forged signature + valid ML-DSA;
- signature over another input's public key set; swapped components;
- non-empty FIPS context; uppercase hex; extra or missing envelope component;
- oversize transaction; too many inputs.

## 4. Non-goals

No activation of v3 admission, mining, P2P relay or contracts. No change to v1/v2
domains. No dependency selection: the backend stays replaceable, which is the
point of D1.

TESTNET NO-GO · MAINNET NO-GO · CONTRACTS INACTIVE.

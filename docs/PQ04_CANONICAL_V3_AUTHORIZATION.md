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

(Superseded for consensus bytes by D8: raw fixed-size fields behind an
`auth_suite` tag. The rules below still apply to the textual envelope used for
display.)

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

### D8. Canonical tagged binary encoding (PQ-04 codec, proposal)

#1601 requires a canonical tagged **binary** transaction format with bounded
parsing before T0. The textual `pqc1:<hex>:<hex>` envelope roughly doubles the
size of every key and signature. D8 replaces it **in consensus bytes**; the text
envelope may remain for RPC/JSON display only.

Status: proposal for review. It changes the byte layout implemented in #1610
(and therefore the preimages #1613 builds on), not the function names.

#### Encoding rules

- All integers are fixed-width little-endian (as in the existing v3 code). No
  varints, so each transaction has exactly one encoding.
- Every variable-meaning field is preceded by a one-byte **tag**. Unknown tags
  are rejected; a tag never selects a weaker scheme (no downgrade).
- Records have a fixed size per tag, so the total length is computable from the
  header alone and checked **before** any allocation or cryptography.
- No trailing bytes. No empty input or output lists.

#### Wire layout (`TxV3Bin`)

| Field | Bytes | Notes |
|---|---|---|
| `version` | u32 | must be 3 |
| `input_count` | u16 | 1 ..= `MAX_INPUTS_V3` |
| inputs | `input_count` × 5,394 | see below |
| `output_count` | u16 | 1 ..= `MAX_OUTPUTS_V3` |
| outputs | `output_count` × 41 | see below |
| `fee` | u64 | |
| `nonce` | u64 | |

Input record (5,394 bytes):

| Field | Bytes | Notes |
|---|---|---|
| `prev_txid` | 32 | raw, not hex |
| `prev_index` | u32 | |
| `auth_suite` | u8 | `0x01` = Ed25519 + ML-DSA-65 v1 (only defined value) |
| `ed25519_public_key` | 32 | |
| `ml_dsa_65_public_key` | 1,952 | |
| `ed25519_signature` | 64 | |
| `ml_dsa_65_signature` | 3,309 | |

Output record (41 bytes):

| Field | Bytes | Notes |
|---|---|---|
| `address_kind` | u8 | `0x01` = `pulseq` v0 (SHA3-256 commitment) — only defined value |
| `commitment` | 32 | the 32 bytes inside the Bech32m `pulseq1` address |
| `amount` | u64 | |

Because `pulse1` has no `address_kind`, a classical-only output cannot be encoded
at all (PQ-07 enforced structurally).

#### Preimages and identifiers

```text
signing_message_v3 = "PulseDAG:unsigned-tx:v3:bin1" (u32 len + bytes)
                   || chain_id (u32 len + UTF-8) || genesis_hash (32)
                   || version || input_count
                   || per input: prev_txid, prev_index, auth_suite, both public keys
                   || output_count || outputs || fee || nonce
txid_v3  = SHA-256(signing_message_v3)
wtxid_v3 = SHA-256("PulseDAG:tx:v3:bin1" (u32 len + bytes)
                   || chain_id || genesis_hash || TxV3Bin wire bytes)
```

Both hybrid components sign the identical `signing_message_v3` (D1, empty FIPS
context). Domain tags move from `pqc1` to `bin1` so no preimage of the textual
layout can be confused with a binary one.

#### Bounded parsing order

1. `len >= 4 + 2`; read `version` (must be 3) and `input_count` (in range).
2. Compute the offset of `output_count`, check `len` covers it, read it (in range).
3. Require `len == 4 + 2 + n_in × 5,394 + 2 + n_out × 41 + 16` exactly.
4. Decode records; reject unknown tags, duplicate `(prev_txid, prev_index)` and
   zero commitment.
5. Only then hand keys and signatures to verification (Ed25519 strict, then
   ML-DSA-65).

`MAX_INPUTS_V3`, `MAX_OUTPUTS_V3` and the derived maximum transaction size are
PQ-10 parameters. The parser takes them as constants so allocation is bounded
even before their final values are chosen.

#### Vectors to ship with the implementation

- Golden: a 1-input/2-output transaction with **real** deterministic hybrid
  signatures (fixed seeds), its wire bytes, `signing_message_v3`, `txid_v3` and
  `wtxid_v3`, cross-checked by an independent re-encoder.
- Negative: wrong version; zero or excessive counts; length one byte short or
  long; unknown `auth_suite` or `address_kind`; duplicate outpoint; zero
  commitment; trailing bytes; signature over another chain or genesis.

Agree: owner, consensus owner (block body and #1613 use these bytes).

## 2.1 D8 convergence contract — proposed, 2026-12-05

Integration evidence: #1630 merged the additive binary codec and witness
preflight; #1635 merged dormant reward claims and uniqueness; #1637 combines
the verifier, wallet signer and UTXO transition. None of these merges selects
a final transaction format or enables production monetary authority.

### Two record classes, one canonical body

The current D8 spend codec rejects zero inputs, whereas the reward claim is
intentionally a zero-input, one-output, zero-amount, zero-fee v3 transaction.
Do not globally relax the spend parser or route a failed binary decode through
the earlier textual encoder. Proposed resolution: preserve the existing
nonzero-input D8 spend bytes and define a separate, strictly bounded reward
record, recognizable by zero input count at the same fixed header offset.

- Spend: unchanged D8 wire, at least one input; positive outputs; checked
  value conservation; both signature components mandatory.
- Reward: exactly 65 bytes (u32 version=3, u16 input_count=0, u16
  output_count=1, u8 address_kind=1, 32-byte nonzero commitment, u64
  amount=0, u64 fee=0, u64 nonce). No signature fields or issuance encoded.
  A distinct reward parser checks exact length and every fixed field before
  converting to the internal Transaction representation.
- Proposed reward identity = SHA-256(length-prefixed ASCII
  "PulseDAG:reward-claim:v3:bin1" || length-prefixed chain_id ||
  32-byte genesis_hash || exact reward wire). Length prefixes are u32 LE.
  Reward witness identity equals its reward identity (no signatures).
  Spend IDs continue to use the D8 bin1 domains above.
- The body decoder dispatches once by input count, never by successful
  fallback. Genesis must be empty; every non-genesis body must have exactly
  one leading reward record and only spends thereafter. Standalone mempool
  accepts spends only. Actual issuance and fee attribution remain exclusively
  in authenticated consensus settlement, not in the reward record.

The 65-byte record and reward domain are proposals requiring consensus-owner
review, not frozen protocol parameters. No compatibility requirement exists
for the never-launched public network.

### Implementation status (updated 2026-12-06)

#1639, merged into `main` at `2cd0522` (exact head `c265353`, full CI green), implements the two record classes as
specified above: the spend parser keeps `input_count` 1..=64; the reward claim is
the 65-byte record with the `PulseDAG:reward-claim:v3:bin1` identity, which is also
its witness id; `signing_message_v3`, `compute_txid_v3` and `compute_wtxid_v3` are
the D8 bin1 definitions; the textual `pqc1` preimages and encoders are removed
with no fallback. The witness root dispatches once by input count, admits a reward
record only first and keeps its current UNAPPROVED framing (only the leaves change).
Of the list below, #1639 covers items 1 (checked sizes, `chain_id` <= 64 bytes,
provisional) and 2, and the wallet-to-UTXO part of 6. Items 3, 4, 5 and the rest
of 6 stay open.

### Required convergence before selecting D8

1. Bind validated local chain/genesis identity once. Bound chain_id byte length
   and all counts before allocations; replace unchecked public size arithmetic
   with checked arithmetic. Final limits depend on PQ-10 measurement.
2. Route wallet signing and core verification through the same
   signing_message_v3_bin, with both signatures over identical bytes. After
   decoding, reconstruct stable txid from the authenticated binding, never
   trust a peer-supplied identity. Reject signatures over the earlier pqc1
   domain, even if both components are individually valid there.
3. Use bin1 stable IDs for UTXO references, conflicts and duplicate detection;
   witness IDs commit to all signature bytes. Do not retain the D7 wtxid-only
   mempool key as the monetary identity: key monetary entries by stable txid,
   bound witness variants and charge verification resources for each variant.
4. Calculate the body commitment from the ordered canonical witness IDs,
   including the first reward ID, with count and a versioned root domain.
   Freeze exact root framing, empty-genesis rule and independent fixtures
   before changing the current UNAPPROVED witness-root diagnostic.
5. Apply the same decoder, authorization, ownership/value and resource rules
   to mempool, block admission, accepted-DAG replay, checkpoint recovery and
   storage reopen. Never treat a successful structural preflight as authority.
   The current in-memory UTXO transition is not a durable monetary writer.
6. Regenerate all golden vectors and record exact-head evidence. Require
   real wallet-derived two-input signatures -> binary encode -> decode ->
   stable IDs -> both-component verification -> UTXO transition and witness
   commitment. Include valid re-signing with unchanged txid/changed wtxid,
   old-domain signatures, wrong chain/genesis, unknown tags, truncation,
   oversized counts, duplicate outpoints, altered fee, wrong owner, reward
   in mempool, missing/duplicate/late reward, nonzero reward amount/fee,
   zero commitment, invalid later spend with no state mutation, conflicting
   multiparent spends, and checkpoint/prune/restart replay equivalence.

Keep implementation dormant until reviewed and independently tested.
No binary/text dual acceptance, no legacy network compatibility fallback,
no public testnet or mainnet GO. Coordinate the shared wire contract with
Claude before changing wallet signing or the consensus call sites.

## 2.2 D9 — fixed-length signature message (adopted by the owner, 2026-12-06)

**Status:** adopted by the owner (Víctor) on 2026-12-06 and recorded in #1601;
implemented in #1650 and merged into `main` through the integration #1654
(`43dfcde`, 2026-12-06). Not a protocol freeze; external review (PQ-12) is still
required. Same-host measurement in #1650: valid 64-input authorization 58.3 ms before
D9 and 22.5 ms with D9; per-input cost 318/337/351 µs at 1/16/64 inputs.

**Problem (measured, #1647):** every input signs the full `bin1` unsigned preimage,
which carries every input's ML-DSA-65 public key (~2 KiB per input; 129,496 bytes at
64 inputs). Both components hash the whole message on every verification, so the
per-input cost grows with the input count and the transaction total is quadratic:
645 µs per hybrid verification at 64 inputs versus 185 µs for a 32-byte message;
47.4 ms for a valid 64-input transaction. Single host, author-run, not a capacity
guarantee.

**Candidate bytes:**

```text
signature_message_v3 = u32 LE len(domain) || domain || SHA3-512(signing_message_v3_bin)
domain               = "PulseDAG:tx-sig:v3:bin1:sha3-512"   (32 bytes)
length               = 4 + 32 + 64 = 100 bytes, fixed
```

- `signing_message_v3_bin` stays the unsigned identity preimage: **txid is unchanged**
  (SHA-256 of that preimage), and the chain/genesis binding stays inside it.
- Both Ed25519 and ML-DSA-65 sign exactly `signature_message_v3`. ML-DSA-65 stays pure
  with an empty FIPS context (D1); no HashML-DSA.
- SHA3-512 keeps 256-bit collision resistance, matching the 512-bit `mu` that ML-DSA
  already derives; SHA-256 would leave about 2^85 quantum (BHT) collision work.
- First four bytes: old message `1c000000` (28), new `20000000` (32). An old `bin1`
  signature never verifies under D9 and there is no fallback.
- wtxid algorithm and wire layout are unchanged; wtxid **values** of re-signed
  transactions change because their witnesses change. Real signed witness-root and
  checkpoint fixtures must be regenerated where they exist.

**Independent vector** (Python stdlib, D8 sample spend: 1 input, keys `0x20/0x21`,
outputs `0x44:42` and `0x55:7`, fee 3, nonce 9, chain `pulsedag-testnet-v3`,
genesis `0xab`×32; txid `b6d3e2ce…` unchanged):

```text
signature_message_v3 =
2000000050756c73654441473a74782d7369673a76333a62696e313a736861332d353132
fcc3693e081609171906c316e260618d44d622ae0fcc89fb6a398e362877354c
56db1c08356670d8f70539e7ca55fc0fa0c79d95e39636a74bd03de878882553
SHA-256 of the message under genesis 0xcd×32:
aab77b4cfd686969b824040aba2c9c1c419732e151317fab17229cc04540ded2
```

**Evidence required to adopt (from the #1601 coordination review):** independent
Python digest vectors; both components over the same message; cross-chain, genesis
and old-domain negatives; wallet signing, verification and codec consumers; measured
1/16/64-input scaling on pinned Rust for Linux and Windows, including the worst-case
invalid last input; and a **block-level aggregate byte and signature budget**. A
fixed-length message removes quadratic hashing but does not by itself bound block
DoS. External cryptographic review (PQ-12) is still required.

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

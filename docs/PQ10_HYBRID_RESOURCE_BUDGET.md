# PQ-10 hybrid authorization resource budget — proposal (#1601)

**Status:** provisional **working values**, chosen on 2026-12-06 by Claude under
explicit owner delegation ("decide tú") and recorded in #1601 as the conservative
benchmark starting point. They are **not adopted network parameters**: adoption needs
the exact minimum-hardware, concurrent and cold-state evidence of section 6, and any
contradicting measurement revises them downward.
Provisional minimum reference hardware: x86-64 VM with 2 vCPU at about 2.1 GHz,
Linux and Windows, 4 GiB RAM as an assumption to verify. The offline budget
`DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS` carries these values and
bounds authorizations and outputs separately; nothing here changes consensus,
mempool, P2P or any live path. All public networks remain NO-GO, monetary
mining OFF and contracts INACTIVE. Numbers come from one author-run benchmark host and
are inputs to a decision, not capacity guarantees or TPS claims.

## 1. What a block must bound

Every v3 spend input carries one hybrid authorization (Ed25519 `verify_strict` AND
ML-DSA-65 over the PQ-04 D9 100-byte message) and 5,394 canonical bytes
(32+4+1+32+1952+64+3309). Outputs are 41 bytes and cost no signature work. The reward
claim is a fixed 65-byte record with no signature. So the two scarce resources per
block are:

- **hybrid authorizations** (CPU): one per spend input, independent of outputs;
- **canonical body bytes** (bandwidth, storage): dominated by inputs.

The existing offline `DormantNativeHybridBodyBudgetV3` bounds transactions, inputs
plus outputs and bytes. It does not bound authorizations separately, so a body of
outputs and a body of inputs with the same item count are treated alike, although
their CPU cost differs by orders of magnitude.

## 2. Measurements (`cargo bench -p pulsedag-core --bench hybrid_authorization`)

Host: Intel Xeon @ 2.1 GHz, 2 vCPU, rustc 1.97 stable, `bench` profile, serial
verification, single session (2026-12-06). One isolated hybrid verification:
277 µs on this host.

| Body | Authorizations | Serial authorization time |
|---|---|---|
| 2 × 64-input tx | 128 | 55.9 ms |
| 128 × 1-input tx | 128 | 49.9 ms |
| 2 × 64-input tx, last signature invalid | 128 | 52.7 ms |
| 4 × 64-input tx | 256 | 103.9 ms |
| 256 × 1-input tx | 256 | 108.6 ms |
| 4 × 64-input tx, last signature invalid | 256 | 111.8 ms |
| 8 × 64-input tx | 512 | 207.0 ms |
| 512 × 1-input tx | 512 | 216.1 ms |
| 8 × 64-input tx, last signature invalid | 512 | 213.6 ms |
| 1 input, 256 outputs (decode / authorize) | 1 | 0.19 ms / 0.73 ms |

Findings:

- With D9 the cost is **linear in authorizations** (~410 µs each including envelope
  decoding) and does not depend on how inputs are spread over transactions.
- A body whose only fault is its final signature costs as much as a valid one: the
  budget must price **attempted** authorizations, not accepted ones.
- Linux and Windows CI on Rust 1.91 (`pq10-hybrid-authorization-cost`) measured
  22.1 / 22.8 ms for one 64-input transaction, consistent with this host.

## 3. Options at the candidate cadences

CPU share is serial authorization time per block interval on this host (one core);
bandwidth counts input bytes only for full blocks at that rate.

| Authorizations per block | Input bytes | 1 block/s | 2 blocks/s (500 ms) | 4 blocks/s (250 ms) |
|---|---|---|---|---|
| 64 | 345,216 | 3 % CPU, 2.8 Mbit/s | 6 %, 5.5 Mbit/s | 11 %, 11.0 Mbit/s |
| **128** | 690,432 | 5 %, 5.5 Mbit/s | **11 %, 11.0 Mbit/s** | 21 %, 22.1 Mbit/s |
| 256 | 1,380,864 | 11 %, 11.0 Mbit/s | 22 %, 22.1 Mbit/s | 43 %, 44.2 Mbit/s |

DAG width multiplies both columns: with w parallel blocks per interval a node verifies
w bodies. Invalid bodies from peers add to that.

## 4. Provisional T0 values (decided 2026-12-06, not frozen)

| Parameter | Candidate | Rationale |
|---|---|---|
| `max_hybrid_authorizations_per_block` | **128** | 11 % of one core at 500 ms on this host; leaves room for DAG width ~3 and invalid work within ~35 % |
| `max_canonical_body_bytes` | **786,432 (768 KiB)** | the **sum of canonical record lengths** (each D8 spend and the 65-byte reward record, with their own headers and trailers): 128 inputs are 690,432; 1,024 outputs are 41,984; record headers and trailers take the rest. See the note below on body framing |
| `max_outputs_per_block` | **1,024** | **including** the reward claim's output; bounds UTXO creation independently of bytes |
| `max_transactions_per_block` | **129** | **including** the reward claim: 128 spends (each needs ≥ 1 authorization) + 1 reward record |
| per-transaction caps | 64 inputs, 256 outputs | unchanged (D8, provisional) |

**What the byte cap counts.** Today the witness-root precheck charges the sum of the
canonical record lengths, computed from the counts. It does not count any framing a
future body encoding may add around the records (a record count, length prefixes,
section tags), and it does not bound memory a caller has already allocated before
calling it. A future body decoder or admission path must either charge that framing
against the same cap or the definition must name it explicitly, and must apply the
cap before it allocates.

Bandwidth: 768 KiB × 2 blocks/s × 8 = **12.58 Mbit/s for one full-block stream**,
before transport framing, headers, duplicate delivery from several peers and
relay overhead; the real per-node figure is a multiple of it.

The byte cap and the cadence are primarily P2P bandwidth decisions; if the selected
cadence is 250 ms, halve the authorization and byte caps to keep the same CPU and
bandwidth envelope.

## 5. Rules independent of the numbers

1. **Count authorizations as spend inputs**, separately from outputs; the reward
   claim counts 0 authorizations and its 65 bytes count toward the byte cap.
2. **Reject before crypto and before allocation.** Records have fixed sizes per tag,
   so exact body bytes and authorization counts follow from header counts. Check every
   cap with checked arithmetic before decoding records or verifying any signature
   (the witness-root precheck already does this for bytes).
3. **Cheap checks first:** structure → UTXO ownership and value (address commitment of
   the input key) → per-input hybrid verification, Ed25519 first (D6), stopping at the
   first failure.
4. **Price attempted work (local policy).** A peer that relays a block or transaction
   failing authorization is charged the authorizations attempted. Per-peer and global
   budgets of attempted authorizations per time window decide throttling and
   disconnection. This is **local resource protection only**: it may delay or drop
   work, but it never decides whether a block is valid.
5. **Mempool uses the same per-transaction caps and keeps pricing by canonical
   bytes** (section 7): with fixed 5,394-byte input records, the per-byte fee already
   charges every authorization for at least 5,394 bytes, so no separate
   authorization weight is needed while that holds.
6. **Merge-set and closure work.** Per-block caps do not bound total work. GHOSTDAG
   `k` bounds the blue anticone, not the number of red blocks nor all merge-set work.
   Two separate mechanisms are needed and must not be mixed:
   - a **deterministic consensus budget over the canonical authenticated closure**
     (blue and red bodies in canonical order), defined by counts only, so that every
     node reaches the same validity result;
   - **local throttling** of invalid, duplicate and excess work (rule 4), which may
     use time windows and local resources.

   Arrival order and wall clock time never determine consensus validity; they may
   only affect when a node does work, not what the result is.

## 6. Evidence still required before freezing

- the same benchmark on the exact minimum supported hardware (provisional reference
  above, to be confirmed on a real instance);
- concurrent block verification, cold and warm UTXO state, storage and network;
- invalid-work accounting tests at the P2P layer;
- the selected cadence and DAG width from #1039;
- the aggregate closure validation/replay budget of rule 6.

These values are provisional; freezing them requires the evidence above and a recorded decision in #1601.

## 7. Mempool pricing of authorizations (rule 5)

The live mempool policy (`mempool_v3`, `accept.rs`, fee estimation RPC) charges a fee
rate per 1,000 canonical bytes; for v3 the size is the exact D8 wire length. Nothing
here changes it. The question was whether hybrid authorizations need a separate
weight term. They do not, under D8 and D9:

- every authorization comes with exactly one 5,394-byte input record, so bytes and
  authorizations grow together. A 1-input, 2-output transaction is 5,500 bytes, 98 %
  of them in the input record;
- the byte cap already implies an authorization cap: 786,432 bytes fit at most 145
  input records, so the 128-authorization cap binds only slightly earlier. Both caps
  stay, so that each remains valid if record sizes change;
- authorization CPU is about 76 µs per KiB of input (410 µs / 5,394 bytes on the
  reference host), the same for every spend, so a per-byte fee is proportional to
  CPU as well as to bandwidth and storage.

Revisit this if input records stop carrying a full ML-DSA-65 signature and public key
(for example aggregated or compressed signatures, or a public key referenced instead
of carried): then bytes would understate CPU, and the fee weight would need an
explicit authorization term. Invalid work is not priced by fees, because it pays
none; rule 4 (attempted-work budgets per peer and globally) covers it.

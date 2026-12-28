# Post-quantum decision register (#1601)

Canonical status of every post-quantum design decision, consolidated from the PQ-04
and PQ-05 proposals. The full rationale stays in those documents, preserved at
immutable commits:

- PQ-04: `docs/PQ04_CANONICAL_V3_AUTHORIZATION.md` at
  `e365462a36607a167e4aefb06eb4758f1fa0a05b` (#1608);
- PQ-05: `docs/PQ05_HYBRID_WALLET.md` at
  `b3e75554c4af79f421b75e194d2f1c2398dbae13` (#1609).

Where this register and those texts disagree, **this register is current**; the
proposal texts are kept as history. Code references are to `main` at
`3314602654221bc242eb653eb84fd8e22e6cfa17` (#1667).

None of this is a protocol freeze. Public testnet and mainnet are NO-GO, monetary
mining is OFF, contracts are INACTIVE, and every v3 path below is dormant. The
internal PQC-specific security review (PQ-12) is still required. Per the owner decision in #1601 on 2026-12-11, external human audit/sign-off is optional, not a mandatory PQ-12 gate; findings closure, exact-candidate evidence and residual-risk disclosure remain required before mainnet.

## Integration decision of 18 December 2026

The protocol owner approved [revision 1](NATIVE_V3_DECISIONS_20261218.md) for PQ-01, PQ-02 and PQ-04. Require strict Ed25519 and pure ML-DSA-65 together from genesis, retain the exact `fips204` 0.5.1 pin and use the bounded D8 wire and chain/genesis-bound D9 signature message. The implementation status below remains separate. Public resource limits, PQ-12 and activation remain open.

## Status legend

- **Implemented**: on `main`, with tests; still dormant and not frozen.
- **Revised**: the original text was replaced by a later decision (named).
- **Superseded**: no longer applies; the replacement is named.
- **Open**: decided in principle, implementation or evidence missing.

## PQ-04: canonical v3 hybrid authorization

| Id | Decision (current form) | Status | Implemented in |
|---|---|---|---|
| D1 | ML-DSA-65 pure external interface with an **empty** FIPS 204 context; the domain lives inside the signed message. | Implemented | #1606, #1614 |
| D2 | Bind chain id and a non-zero 32-byte genesis hash (`ChainBindingV3`); chain id 1..64 bytes. | Implemented | #1610, #1639 |
| D3 | Protocol version bound in the signed bytes. **Revised by D8:** `version = 3` (u32 LE) is the first field of the transaction **wire**; in the `bin1` identity preimage it follows the prefix `lp(domain) ‖ lp(chain_id) ‖ genesis_hash`, and the domain names `v3:bin1`. D9 signs a digest of that whole preimage. The textual `pqc1` framing no longer applies. | Implemented (revised) | #1639 |
| D4 | `txid` over unsigned bytes (stable), `wtxid` over the signed wire. | Implemented | #1610, #1639 |
| D5 | Canonical signature bytes. **Superseded by D8** for consensus bytes (raw fixed-size fields behind `auth_suite`). Still current: Ed25519 `verify_strict`, ML-DSA hint canonicity (Wycheproof), AND only, `pqc1` text form for display. | Superseded in part | #1605, #1606, #1618 |
| D6 | Structural checks before cryptography; Ed25519 first, ML-DSA skipped on failure; numeric limits from PQ-10. | Implemented (order); limits Open | #1606, #1614; limits #1655 |
| D7 | Carriage and mempool bytes. **Revised by D8 and §2.1:** carried as the D8 wire; the mempool must key by **stable txid** and track witness variants (§2.1 item 3), not by wtxid as first written. Block commitment covers wtxids. | Implemented (dormant index); live ingress Open | witness root #1613, #1644; mempool #1665 via #1667 |
| D8 | Single tagged binary codec `bin1`: exact-length decoding, fixed record sizes, provisional caps 64 inputs and 256 outputs. | Implemented | #1618, #1639 |
| §2.1 | Reward claim as a separate fixed 65-byte record with its own domain; the spend parser never accepts it; one dispatch by input count. | Implemented | #1639; vectors #1644 |
| §2.1 items 3-6 | Mempool by stable txid; frozen witness-root framing; same rules in block admission, replay, checkpoint, reopen; multiparent and restart equivalence. | Items 3 and 4 implemented (dormant); live admission, items 5 and 6 Open | #1665 via #1667; #1644 |
| D9 | Sign `u32le(32) ‖ "PulseDAG:tx-sig:v3:bin1:sha3-512" ‖ SHA3-512(bin1 preimage)` (100 bytes) instead of the preimage. Owner decision 2026-12-06. | Implemented | #1650 via #1654 |

## PQ-05: hybrid wallet

| Id | Decision (current form) | Status | Implemented in |
|---|---|---|---|
| W1 | Hybrid keys only from seed keystores (v2); no ML-DSA secret stored, re-derived on unlock. | Implemented | #1612 |
| W2 | Independent derivation trees: Ed25519 by SLIP-0010; ML-DSA seed from a hardened HMAC-SHA512 chain with label `"PulseDAG ml-dsa-65 seed v1"`, then `KeyGen_internal`; path version `2'`. Golden vectors included. | Implemented | #1612 |
| W3 | Hedged ML-DSA-65 with OS randomness (refused on RNG failure), sign-then-verify. **Revised:** within the wallet signing API, the only non-transaction hybrid signature is W5's backup receipt, under a closed domain enum; no wallet API signs arbitrary bytes. PQ-08 checkpoint signatures are outside the wallet, with their own domain and trust boundary (externally pinned keys). | Implemented | #1616 and #1634 via #1637; #1641 |
| W4 | Zeroization of seeds, chain intermediates and secrets; redacted `Debug`; documented limit on by-value copies. | Implemented | #1612 |
| W5 | Backup by mnemonic; backup verification receipt v2 signed by the hybrid anchor under `PulseDAG:wallet-backup-verification:v2`; watch-only manifests carry hybrid envelopes. | Implemented | #1612, #1641 |
| W6 | `pulseq1` addresses in **Bech32m** (HRP `pulseq`, version 0, SHA3-256 commitment). **Supersedes** the first-written `pulseq1` + 64 hex form. | Implemented | #1611 |
| W7 | Keystore metadata. **Revised:** implemented as watch-only manifest version 2 (`WALLET_WATCH_ONLY_VERSION_HYBRID`), not as a `hybrid-v1` scheme string; no new secret format. | Implemented (revised) | #1612 |

## Other post-quantum decisions

| Id | Decision | Status | Where |
|---|---|---|---|
| PQ-07 | Reward claims and all new v3 outputs require canonical `pulseq1`; classical `pulse1` outputs have no v3 encoding. Maturity, fees and supply proofs remain. | Implemented (encoding); proofs Open | #1615, #1618; maturity tests #1656 |
| PQ-08 | Dormant hybrid checkpoint verifier against externally pinned keys, own domain. | Implemented (dormant) | #1642 |
| PQ-10 | Provisional working values: 128 hybrid authorizations, 786,432 canonical record bytes, 1,024 outputs and 129 records per block at 500 ms (reward claim included). Today they are checked from counts by the offline witness-root inspection of already constructed transactions, before encoding; this is not wire-ingress or allocator protection. Chosen under owner delegation, **not adopted network parameters**; the proposal is non-normative. | Open | #1647; proposal #1655 (non-normative) |
| PQ-12 | Internal PQC-specific cryptographic/security review by ChatGPT, Claude and Codex before mainnet; optional external human audit. | Revised; review Open | #1601 owner decision 2026-12-11; dossier #1658 (preparation only, non-normative) |

The dormant mempool index in #1667 recomputes stable txid and tracks bounded
verified witness variants. Its caller must supply an authenticated immutable UTXO
view, fresh epoch, historical txid uniqueness and authorization budget. Wire-byte
and metadata caps are not a measured heap bound. There is no live v3 ingress or
production monetary authority yet.

### Spend-authorization authority (candidate)

`crates/pulsedag-core/src/spend_authorization_v3.rs` is the only caller of the raw
hybrid spend validator. The dormant mempool index and the GD-08 replay consume its
proof types, which cannot be built without verifying ownership, conservation, the
stable txid and both D9 signatures. `SpendProvenanceV3::authorize_body` is the entry
used by the general GD-08 transition in `gd08_ledger_v3.rs`. Neither adds a runtime
consumer.

The protocol owner decided on 26 December 2026 to **retire, not migrate**, the
seconds-based `types::Block` monetary adapter (`state_replay_v3` and the mined, P2P,
template and live-settlement modules built on it). It verifies Ed25519-only v2
transfers, and its Merkle root commits to txids, which exclude v3 signatures, so it
cannot bind hybrid witnesses. The six modules, their storage
bootstrap and their tests are deleted, and `scripts/v3_monetary_reachability.py`
rejects any return of them, test code included. A persisted monetary sidecar is still
refused everywhere.

## Changing this register

Record a new or changed decision in #1601 first, then update the row here in the
same pull request as the code that implements it, naming the superseded text.

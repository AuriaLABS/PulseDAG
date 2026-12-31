# Native v3 public-testnet identity candidate

**Status: CANDIDATE / NOT FROZEN / NOT LAUNCH-READY.** This document proposes one coherent public-testnet profile for review. It does not create a network identity, enable mining, or authorize deployment. The owner’s current software release target is **1.0.0**. “Native v3” below names the proposed protocol/header family and must not be read as a decision to ship software version 3.0.0.

## Decisions already recorded

- PulseHash matrix v1.1, Q64 work and D=8 retarget damping: activation approved on 19 December 2026 in [#1809](https://github.com/AuriaLABS/PulseDAG/pull/1809), tracked by [#1628](https://github.com/AuriaLABS/PulseDAG/issues/1628). Runtime migration remains in progress.
- Native GD-08 monetary authority: approved and authorized on 19 December 2026 in [#1810](https://github.com/AuriaLABS/PulseDAG/pull/1810), with rules recorded in [MONETARY_POLICY_V3_0_0.md](MONETARY_POLICY_V3_0_0.md). Production writer, authenticated identity and network-bound activation remain incomplete.
- Public testnet GO: not granted. [#781](https://github.com/AuriaLABS/PulseDAG/issues/781) remains the sole GO record. Mainnet GO is a later, separate decision.

## Proposed candidate profile

| Field | Candidate value | Authority / remaining limit |
| --- | --- | --- |
| Human-readable pre-genesis label | `pulsedag-public-testnet-v3-2027-candidate-01` | Proposed namespace only; not a chain ID or frozen identity. |
| Effective chain ID | Derived lowercase 64-character SHA-256 value | Derive only after the algorithm digest, canonical consensus/config digest and dormant genesis recipe are final. Use the acyclic procedure in [POW_PULSEHASH_IDENTITY_STUDY.md](POW_PULSEHASH_IDENTITY_STUDY.md); never feed the final genesis hash into its own derivation. |
| Signing domain | `pulsedag:v3:public-testnet:2027-candidate-01` | Proposed signature-separation label; matches the current draft gate's namespace. Freeze together with the effective chain ID and nonzero genesis hash; never reuse on mainnet. |
| PulseHash spec digest | `70347c83b67766b02625b5d289c86b4b654600e40d6f2d925cc3f94eab150783` | Exact matrix v1.1 digest recorded by #1809; bytes remain to be independently checked in the final build/manifest. |
| D=8 work-rule digest | `bae71ee5ef63b7321725a516a1fbe81dc095787b2676572e2995d34fe9dae37c` | Rules that count blue blocks, adopted on 31 December 2026 in place of `aefa0aba…` from #1809 ([GD08_BLOCK_RATE.md](GD08_BLOCK_RATE.md)). Only the last offline vector below uses it; bytes remain to be independently checked in the final build/manifest. |
| Block / proof | Native header v3; PulseHash matrix v1.1; Q64 work; D=8 | Profile approved for activation; exact runtime and per-identity binding are still pending. No KHeavyHash fallback. |
| GHOSTDAG candidate | K=32; 1–8 distinct ascending direct parents; 128 headers in the bounded comparison, provisional merge set of 256 in the incremental index | Experimental candidate from the 18 December decision. K, graph/merge-set resource bounds and adversarial operating envelope still require final measurement and versioned freeze. |
| Cadence / retarget | 500,000,000 ns target interval; D=8 selected-parent history, counting blue blocks | PulseHash retarget rules are pinned; final genesis timestamp and complete branch history rules must be included in the frozen config digest. |
| Authorization | Strict Ed25519 **and** pure ML-DSA-65 from genesis, over the same D9 message | Integrate and verify on every monetary ingress; no classical-only public path. |
| Monetary ordering | Only Selected and MergeBlue positions advance economic time and settle transactions/rewards. MergeRed bodies must still validate; red positions create no spendable outputs and receive no subsidy or fees. | GD-08 authority approved; the incremental writer is under study. Production acceptance, bounded recovery and finality evidence remain open. |
| Smart contracts | Disabled | Must remain inactive on testnet and mainnet v3.0. |
| Mainnet | No values proposed | Requires a separately derived chain ID, genesis, signing domain, P2P identities and endpoints after the public-testnet evidence period. |

## Identity material deliberately left unset

These values cannot be honestly derived from the current evidence and must not be fabricated:

1. Final K/parent/anticone and merge-set limits, plus the complete versioned selected/blue/red and transaction-order policy.
2. Canonical configuration digest and algorithm-spec digest for the exact accepted policy.
3. Frozen genesis timestamp, roots and complete dormant genesis recipe; then the independently computed genesis hash.
4. Exact source-tree SHA, reproducible node/miner artifact digests and rendered config digest.
5. Bootnode peer IDs/multiaddrs, public endpoints, DNS/TLS ownership and operator roster.
6. Independent testnet/mainnet isolation evidence and identity-bound startup/submission checks.

Until items 1–3 are final, no effective chain ID or genesis hash exists for this proposal. Once they are final, compute and verify the full manifest independently, then bind items 4–6 to that same exact candidate before considering a testnet GO.

## Acyclic derivation, manifest and isolation contract

Follow the framing in [POW_PULSEHASH_IDENTITY_STUDY.md](POW_PULSEHASH_IDENTITY_STUDY.md), with an explicitly versioned **preimage derivation domain**. The proposed derivation-domain literal is `PulseDAG/PulseHash/pre-genesis-public-testnet/v1`; it is not the signing domain above and is not an already approved identity value. Freeze this exact literal and the canonical encoder before hashing; do not silently reuse the study domain as production authority.

1. Canonicalize a versioned config containing the proposed network label, the exact PulseHash specification digest `70347c83b67766b02625b5d289c86b4b654600e40d6f2d925cc3f94eab150783` and D=8 work-rule digest `bae71ee5ef63b7321725a516a1fbe81dc095787b2676572e2995d34fe9dae37c`, frozen GHOSTDAG/GD-08/authorization/codec rules, cadence, timestamp policy and resource bounds. Specify field order, widths, endianness and text encoding. Exclude the derived ID, final genesis hash, manifest signature and all post-genesis state.
2. Compute the config digest from those exact canonical bytes.
3. Serialize the unmined, zero-issuance genesis recipe under the human-readable label: frozen timestamp, canonical empty roots, no parents, zero nonce and the consensus-defined genesis score/work/height. The recipe contains neither the effective ID nor final genesis hash.
4. Derive the effective ID as SHA-256(LP(domain) || LP(network_label) || raw_pow_spec_sha256 || raw_work_rules_sha256 || raw_config_digest || LP(canonical_genesis_recipe)). Each digest is its raw 32-byte value. LP is a u32 little-endian byte length followed by the bytes. This keeps the study framing while binding the approved D=8 work rules explicitly; freeze the exact production domain literal and publish its test vectors before use. Record the full preimage bytes. The final genesis hash is never a derivation input.
5. Rebuild the final genesis under that effective ID and hash its canonical header separately. Verify all bytes with the real v3 constructor and an independent implementation before publishing values.

The next manifest version must distinguish the human-readable network label from the 64-hex effective chain ID and state which value is consumed by headers, signatures, P2P and wallets. The existing v1 draft shape gate checks field syntax and optional local byte equality only. It has no commitments for both PulseHash digests, canonical config/recipe, effective ID, or identity authority signature; a shape PASS is not genesis validation, provenance, authority, or GO. Extend it only with exact versioned fields, a locally pinned authority key, domain-separated manifest signature, independently checked genesis and verified build provenance. Never treat a self-signed manifest or local file hashes as a trust root.

| Consumer | Required positive check | Isolation vector (must fail closed) |
| --- | --- | --- |
| Node / P2P / recovery | Trusted local manifest matches config, effective ID, genesis and proof; peer ancestry validates under it. | Foreign v1/v2, study, mainnet, wrong config/genesis, foreign checkpoint, changed signer, or peer-selected proof; reject before staging or state mutation. |
| CPU miner / RPC | Authenticated template derives exact target from local accepted ancestry and generation. | Node/miner identity mismatch, KHeavyHash or alternate profile, wrong bits, foreign ancestry, or a stale write proposal must fail closed. Revalidate a retained late solution against the current journal. |
| Wallet | Pin identity before signing; bind chain and genesis in the required D9 Ed25519 AND ML-DSA-65 payload. | Foreign signing domain/genesis, one-field substitution, missing component, or mismatched node; reject before signing and broadcast. |
| Application / inventory | Contracts remain disabled; bootnode keys/endpoints have separately verified ownership. | Cross-network domain substitution, reused peer identity, or DNS/TLS ownership mismatch; reject. |

Add pairwise testnet/mainnet mutation vectors for chain ID, genesis, config/consensus digest, signing domain and peer identity when a later mainnet candidate exists. These are required tests, not evidence already completed.

## Offline evidence: proposed framing only (20 December 2026)

The exact LF-normalized proof and D=8 rule bytes were independently hashed: 2,048 and 1,524 bytes respectively, matching both commitments above. The existing offline identity test suite now includes three additional regressions: exact approved fixture commitments, a synthetic 233-byte length-prefixed framing vector (golden SHA-256 checked with `sha256sum`), and mutations of every input, swapped digest order, and rejection of ASCII-hex instead of raw digests. The vector uses the label `pulsedag-public-testnet-v3-framing-only`, dummy configuration bytes and a deliberately non-header recipe. Its digest is **not** a proposed testnet ID or genesis. The offline exercise below covers native serialization. The final encoder, public genesis, authority signature, infrastructure and network isolation remain pending.

## Offline native genesis rehearsal (29 December 2026)

[The test vector](fixtures/offline_genesis_1049.json) uses the separate label `offline-genesis-1049`, signing label `offline:1049:d9` and synthetic timestamp `1800000000123456789` ns. Never copy them into a network configuration. This file contains no signing keys or signatures. The shape gate still accepts only its original draft schema.

[Python](../scripts/tests/test_v3_public_testnet_identity_shape_gate.py) constructs the empty roots and header using the independent header oracle. [Rust](../crates/pulsedag-core/tests/offline_genesis_1049.rs) constructs both envelopes using `dormant_native_genesis_envelope_v3_ns` and reads the monetary, proof and resource parameters from the source. Both implementations compare the following bytes with the same fixture.

1. For the 367-byte rehearsal config, encode LP of each ASCII string in order — `PulseDAG/PulseHash/config-rehearsal/v1`, network label, offline signing label, and the actual D9 domain `PulseDAG:tx-sig:v3:bin1:sha3-512`. The two labels are distinct from the transaction signature domain. Append raw SHA-256 commitments to the matrix, work rules, monetary policy and cadence, in that order.
2. Append little-endian fields in order — header version, minimum target bits and proof limit bits (three u32), interval ns (u64), retarget window (u32), maximum future drift ns (u64), K, direct parent limit and provisional merge limit (three u32), maximum ordinary inputs and outputs (two u16), and timestamp ns (u64). Finish with LP of the ASCII test tag `GD08-eligible-only/D9-Ed25519+ML-DSA-65/bin1/contracts-off`. This tag describes the fixture and cannot replace a complete versioned consensus specification.
3. Compute the config digest. Serialize the 244-byte native recipe under the offline label, then hash the 420-byte preimage described above. Re-encode the same zero-issuance header under the resulting 64-character ID and hash the 288 bytes. Compare the 210-byte unsigned D=8 startup payload with the study constructor from #1829. No signed release or launch authority follows from this comparison.

The negative cases change the signing label, network label, one nanosecond or the merge budget. The effective ID, genesis and unsigned pin must change together. Rust also rejects a foreign ID paired with the original genesis and a timestamp mismatch. These checks cover serialization and binding only. The public timestamp, resource budgets, canonical policy bytes, trust root and infrastructure inventory remain open in #1049.

The rehearsal ID differs from the reserved K=32 settlement ID used for GD-08 loopback mining. The v1 draft rejects both as network labels. Neither the issuance and cadence fingerprints nor the fixture tag distinguish the revised rule 2 in #1863. A spend carried by an ancestor may appear again if it has yet to settle. Before deriving a public ID, bind this rule and the rest of the versioned settlement policy in a new canonical config. Preserve the v1 rehearsal bytes for comparison.

## Offline tree-root rehearsal (30 December 2026)

The [flat-root vector](fixtures/offline_genesis_1049.json) remains byte-for-byte unchanged as a rejection case. The [tree-root vector](fixtures/offline_genesis_1049_tree.json) follows [the native state tree](STATE_ROOT_TREE_V3.md) in #1870. Both use the same synthetic labels and timestamp. The 367-byte configuration stays unchanged in this comparison. The new empty root changes the recipe, identity, genesis header, genesis hash and unsigned D=8 payload. The native startup constructor must reject the old identity paired with its old genesis. Both rehearsal IDs and the K=32 settlement ID remain invalid as v1 draft network labels.

## Offline GD-08 revision comparison (30 December 2026)

The [third test vector](fixtures/offline_genesis_1049_rules.json) keeps the tree recipe and uses the config label `PulseDAG/PulseHash/config-rehearsal/v2`. Append the raw 32-byte SHA-256 digest of the following offline record to the configuration.

1. LP of ASCII `PulseDAG/GD08/offline-rules/v1` with a little-endian u32 byte count.
2. Six ordered pairs of single bytes (rule number, revision), encoded as hex `0101 0202 0301 0401 0501 0601`. The slots correspond to order, repetition, eligibility, allocation, maturity and recovery in [GD-08](NATIVE_V3_DECISIONS_20261218.md). These revision numbers are local to the test. In slot 2, revision 1 rejects a repeated spend from the block's past, while revision 2 rejects a previously settled spend and permits another attempt for an unsettled spend. Both reject duplicates within a body.
3. Little-endian u32 value 7,200 for the eligible intervals to maturity.

Changing any one revision or the maturity changes the config digest, identity, genesis and unsigned D=8 payload. The workflow also requires two existing Rust tests to exercise the semantics of #1863. Editing prose has no effect on the bytes. This is a proposed test encoding only. Freezing any public policy requires separate review and explicit identity parameters.

## Offline merge depth (31 December 2026)

The merge depth of [#1873](GD08_DEPTH_LIMITS.md) is a consensus rule: a block with a direct parent more than 4,800 in blue score below its selected parent is invalid. The third vector does not name it, so two nodes with different limits would share one identity and could still split. The [fourth test vector](fixtures/offline_genesis_1049_depth.json) closes that gap in a new offline record. It uses the label `PulseDAG/GD08/offline-rules/v2`, the same six pairs and maturity, and then the merge depth as a little-endian u64. The digest again ends the configuration. Rust reads the value from the code that applies it.

Any other depth changes the config digest, identity, genesis and unsigned D=8 payload. The finality depth of 28,800 is left out on purpose: it depends on what a node saw, and a node that uses another one follows the same consensus. The earlier vectors stay byte-for-byte unchanged. The signed rehearsal below still uses the third one. This remains a proposed test encoding.

## Signed offline settlement rehearsal

The [integration test](../crates/pulsedag-core/tests/offline_genesis_1049/authenticated.rs) uses only the GD-08 revision vector above. It reconstructs the expected D=8 payload locally before authenticating it with a synthetic Ed25519 and ML-DSA-65 key pair. The resulting binding supplies both the PulseHash profile and the GD-08 chain. Separate test keys sign the D9 spend.

The test builds a single in-memory branch at the production cadence. The first reward must remain unavailable at score 7,200 and mature at 7,201. At 7,202 a spend must settle exactly once, with its fee and output accounted for. The test keeps the local transaction ID fixed while changing the signing chain, genesis or one signature component. Each such draft must fail without changing the selected state. Repeating the settled transaction must also fail.

These deterministic test keys are public and have no authority. The rehearsal grants no startup permission and supplies no public network parameters, trusted key distribution, durable recovery or release approval.

## Offline difficulty rule (31 December 2026)

The [fifth vector](fixtures/offline_genesis_1049_blue.json) replaces the work-rule digest of the fourth by that of the [rules that count blue blocks](fixtures/pulsehash_v1_1_work_profile_d8_blue.txt), in the configuration, the chain preimage and the unsigned pin. Nothing else changes. The signed rehearsal still uses the third vector.

## CPU miner integration boundary

The normal miner still selects its historical proof through `apps/pulsedag-miner/src/protocol_pow.rs`. #1850 binds solutions to authenticated templates. #1855 adds the incremental GD-08 journal, and #1860 serves work from that journal in process. #1861 adds a study worker and a loopback HTTP router. #1863 selects pending spends from the live set of the selected tip. Production must authenticate the node identity, derive the target from accepted ancestry and use PulseHash without a legacy fallback.

The journal rejects a stale write proposal. A retained job may still yield a valid sibling after a peer block arrives. Recheck the full solution against the current journal before publication. Unknown or evicted jobs cannot authorize a submission. Replaying a nonce already acknowledged by that retained job returns the same receipt. The in-memory receipt cache does not survive restart.

## Launch status

**Testnet NO-GO · Mainnet NO-GO · Monetary mining OFF · Contracts INACTIVE.**

This candidate proposal changes none of the runtime gates or pre-GO templates in `configs/public-testnet/`.

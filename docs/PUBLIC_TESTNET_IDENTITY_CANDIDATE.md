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
| D=8 work-rule digest | `aefa0aba21c331ddaa00269f771c4de68d7a646a5543f069f641a5785101eab6` | Exact approved work-rule digest recorded by #1809; bytes remain to be independently checked in the final build/manifest. |
| Block / proof | Native header v3; PulseHash matrix v1.1; Q64 work; D=8 | Profile approved for activation; exact runtime and per-identity binding are still pending. No KHeavyHash fallback. |
| GHOSTDAG candidate | K=32; 1–8 distinct ascending direct parents; maximum 128 headers in the bounded comparison | Experimental candidate from the 18 December decision. K, graph/merge-set resource bounds and adversarial operating envelope still require final measurement and versioned freeze. |
| Cadence / retarget | 500,000,000 ns target interval; D=8 selected-parent history | PulseHash retarget rules are pinned; final genesis timestamp and complete branch history rules must be included in the frozen config digest. |
| Authorization | Strict Ed25519 **and** pure ML-DSA-65 from genesis, over the same D9 message | Integrate and verify on every monetary ingress; no classical-only public path. |
| Monetary ordering | Only Selected and MergeBlue positions advance economic time and settle transactions/rewards. MergeRed bodies must still validate; red positions create no spendable outputs and receive no subsidy or fees. | GD-08 authority approved; production writer, cross-branch transaction-ID edge cases, maturity/finality vectors and reorg/replay validation remain open. |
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

1. Canonicalize a versioned config containing the proposed network label, the exact PulseHash specification digest `70347c83b67766b02625b5d289c86b4b654600e40d6f2d925cc3f94eab150783` and D=8 work-rule digest `aefa0aba21c331ddaa00269f771c4de68d7a646a5543f069f641a5785101eab6`, frozen GHOSTDAG/GD-08/authorization/codec rules, cadence, timestamp policy and resource bounds. Specify field order, widths, endianness and text encoding. Exclude the derived ID, final genesis hash, manifest signature and all post-genesis state.
2. Compute the config digest from those exact canonical bytes.
3. Serialize the unmined, zero-issuance genesis recipe under the human-readable label: frozen timestamp, canonical empty roots, no parents, zero nonce and the consensus-defined genesis score/work/height. The recipe contains neither the effective ID nor final genesis hash.
4. Derive the effective ID as SHA-256(LP(domain) || LP(network_label) || raw_pow_spec_sha256 || raw_work_rules_sha256 || raw_config_digest || LP(canonical_genesis_recipe)). Each digest is its raw 32-byte value. LP is a u32 little-endian byte length followed by the bytes. This keeps the study framing while binding the approved D=8 work rules explicitly; freeze the exact production domain literal and publish its test vectors before use. Record the full preimage bytes. The final genesis hash is never a derivation input.
5. Rebuild the final genesis under that effective ID and hash its canonical header separately. Verify all bytes with the real v3 constructor and an independent implementation before publishing values.

The next manifest version must distinguish the human-readable network label from the 64-hex effective chain ID and state which value is consumed by headers, signatures, P2P and wallets. The existing v1 draft shape gate checks field syntax and optional local byte equality only. It has no commitments for both PulseHash digests, canonical config/recipe, effective ID, or identity authority signature; a shape PASS is not genesis validation, provenance, authority, or GO. Extend it only with exact versioned fields, a locally pinned authority key, domain-separated manifest signature, independently checked genesis and verified build provenance. Never treat a self-signed manifest or local file hashes as a trust root.

| Consumer | Required positive check | Isolation vector (must fail closed) |
| --- | --- | --- |
| Node / P2P / recovery | Trusted local manifest matches config, effective ID, genesis and proof; peer ancestry validates under it. | Foreign v1/v2, study, mainnet, wrong config/genesis, foreign checkpoint, changed signer, or peer-selected proof; reject before staging or state mutation. |
| CPU miner / RPC | Authenticated template derives exact target from local accepted ancestry and generation. | Node/miner identity mismatch, KHeavyHash or alternate profile, wrong bits, foreign ancestry, or stale generation; refuse work/submission. |
| Wallet | Pin identity before signing; bind chain and genesis in the required D9 Ed25519 AND ML-DSA-65 payload. | Foreign signing domain/genesis, one-field substitution, missing component, or mismatched node; reject before signing and broadcast. |
| Application / inventory | Contracts remain disabled; bootnode keys/endpoints have separately verified ownership. | Cross-network domain substitution, reused peer identity, or DNS/TLS ownership mismatch; reject. |

Add pairwise testnet/mainnet mutation vectors for chain ID, genesis, config/consensus digest, signing domain and peer identity when a later mainnet candidate exists. These are required tests, not evidence already completed.

## Offline evidence: proposed framing only (20 December 2026)

The exact LF-normalized proof and D=8 rule bytes were independently hashed: 2,048 and 1,524 bytes respectively, matching both commitments above. The existing offline identity test suite now includes three additional regressions: exact approved fixture commitments, a synthetic 233-byte length-prefixed framing vector (golden SHA-256 checked with `sha256sum`), and mutations of every input, swapped digest order, and rejection of ASCII-hex instead of raw digests. The vector uses the label `pulsedag-public-testnet-v3-framing-only`, dummy configuration bytes and a deliberately non-header recipe. Its digest is **not** a proposed testnet ID or genesis. The production encoder, independent real genesis reconstruction, authority signature, infrastructure and network isolation remain pending.

## CPU miner integration boundary

The current production miner still resolves legacy-v1 / activated-v2 PoW in `apps/pulsedag-miner/src/protocol_pow.rs`; its PulseHash CPU job helper is gated as an offline study. The CPU path must be migrated to native-v3 PulseHash and consume an authenticated, generation-bound RPC template. It must recheck the selected proof and target, reject stale generations at submission, and never fall back to KHeavyHash. The serialized GD-08 writer and daemon acceptance path must commit and publish the same validated generation before this can be called production integration.

PR [#1804](https://github.com/AuriaLABS/PulseDAG/pull/1804) currently checks the D=8 CPU jobs against local replay before nonce search. That regression is useful evidence but does not itself switch the production miner.

## Launch status

**Testnet NO-GO · Mainnet NO-GO · Monetary mining OFF · Contracts INACTIVE.**

This candidate proposal changes none of the runtime gates or pre-GO templates in `configs/public-testnet/`.

# Native v3 public-testnet identity candidate

**Status: CANDIDATE / NOT FROZEN / NOT LAUNCH-READY.** This document proposes one coherent public-testnet profile for review. It does not create a network identity, enable mining, or authorize deployment.

## Decisions already recorded

- PulseHash matrix v1.1, Q64 work and D=8 retarget damping: activation approved on 19 December 2026 in [#1809](https://github.com/AuriaLABS/PulseDAG/pull/1809), tracked by [#1628](https://github.com/AuriaLABS/PulseDAG/issues/1628). Runtime migration remains in progress.
- Native GD-08 monetary authority: approved and authorized on 19 December 2026 in [#1810](https://github.com/AuriaLABS/PulseDAG/pull/1810), with rules recorded in [MONETARY_POLICY_V3_0_0.md](MONETARY_POLICY_V3_0_0.md). Production writer, authenticated identity and network-bound activation remain incomplete.
- Public testnet GO: not granted. [#781](https://github.com/AuriaLABS/PulseDAG/issues/781) remains the sole GO record. Mainnet GO is a later, separate decision.

## Proposed candidate profile

| Field | Candidate value | Authority / remaining limit |
| --- | --- | --- |
| Human-readable pre-genesis label | `pulsedag-public-testnet-v3-2027-candidate-01` | Proposed namespace only; not a chain ID or frozen identity. |
| Effective chain ID | Derived lowercase 64-character SHA-256 value | Derive only after the algorithm digest, canonical consensus/config digest and dormant genesis recipe are final. Use the acyclic procedure in [POW_PULSEHASH_IDENTITY_STUDY.md](POW_PULSEHASH_IDENTITY_STUDY.md); never feed the final genesis hash into its own derivation. |
| Signing domain | `pulsedag:v3:testnet:public-2027-candidate-01` | Proposed domain label. Freeze together with the effective chain ID and nonzero genesis hash; never reuse on mainnet. |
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

## CPU miner integration boundary

The current production miner still resolves legacy-v1 / activated-v2 PoW in `apps/pulsedag-miner/src/protocol_pow.rs`; its PulseHash CPU job helper is gated as an offline study. The CPU path must be migrated to native-v3 PulseHash and consume an authenticated, generation-bound RPC template. It must recheck the selected proof and target, reject stale generations at submission, and never fall back to KHeavyHash. The serialized GD-08 writer and daemon acceptance path must commit and publish the same validated generation before this can be called production integration.

PR [#1804](https://github.com/AuriaLABS/PulseDAG/pull/1804) currently checks the D=8 CPU jobs against local replay before nonce search. That regression is useful evidence but does not itself switch the production miner.

## Launch status

**Testnet NO-GO · Mainnet NO-GO · Monetary mining OFF · Contracts INACTIVE.**

This candidate proposal changes none of the runtime gates or pre-GO templates in `configs/public-testnet/`.

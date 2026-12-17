# PulseDAG Mining Protocol v3

Status: external miner contract candidate for issue #1037. This document freezes the structural v3 wire/domain format implemented by the RPC facade; concrete mainnet/testnet identity values remain governed by #1049 and are not frozen here. It does not authorize mainnet launch. Launch authority remains #781 / #794.

## First-network migration boundary — 2026-12-17

This document describes the existing facade, including historical compatibility behavior. It is not a specification of production PulseHash admission. The first public network will use the owner-selected matrix v1.1 / Q64 / D=8 profile and hybrid `pulseq1` reward addresses; `pulse1` examples below belong to the prototype facade. No legacy template/proof/address fallback or predecessor-network compatibility is authorized. Do not treat protocol version 3 alone as proof that a job is issued under the approved native identity.

#1752 integrates an opt-in header verifier. Offline mining jobs pin the accepted generation and complete header-history commitment; the live migration must bind the job to the authenticated algorithm/configuration/genesis, exact canonical target and previous accepted state, then verify freshness inside the same serialized writer boundary that commits monetary state. A successful share is not an accepted block. The test-only router is not a public mining endpoint. See the [selected proof contract](POW_PULSEHASH_SELECTION_REVIEW.md) and #1628/#1466.

## Stable endpoints

The endpoint paths and request shapes remain compatible:

- `POST /mining/template`
- `POST /mining/submit`

The template request remains:

```json
{"miner_address":"pulse1..."}
```

No new required request field is introduced, so existing CPU/GPU miner clients keep compiling and older JSON remains valid.

## Protocol identity

`protocol_version` is `3` at the external facade.

The externally visible template identity is:

```text
v3:<protocol-identity-fingerprint>:<internal-template-id>
```

Newly issued legacy v3 work persists the exact protocol fingerprint in the durable lower-layer template record before it is returned to a miner; submit reloads that issued record instead of deriving identity from mutable tip/height state. Activated-v2 work reuses the fingerprint already embedded in its internal v2 template ID. A valid-looking substituted fingerprint therefore fails before reconciliation or lower-layer submission, while a correct issued fingerprint remains stable across chain advancement and reconnect/restart. Concrete Q4 mainnet/testnet identity values remain governed by #1049. The internal suffix is preserved byte-for-byte so the facade can recover the lower-layer durable template identity after reconnect/restart. The submit parser still accepts the earlier `v3:<internal-template-id>` development form for compatibility.

`job_id` is stable for a template:

```text
v3-job-<SHA3-256("pulsedag:mining:v3:job|" + template_id)>
```

`submit_id` is stable for an exact candidate:

```text
v3-submit-<SHA3-256("pulsedag:mining:v3:submit|" + template_id + "|" + block_hash)>
```

Golden vectors are frozen in `mining_submit_v3::tests::task37_protocol_identity_golden_vectors_are_frozen`.

## Bounded new-work notification / invalidation contract

Every template response is itself the latest bounded notification snapshot and includes:

- `work_sequence`: monotonic process-local work revision;
- `work_token`: SHA3-256 digest of network, height, selected tip, parents, target/difficulty, mempool fingerprint/count and programmable-fee-hook activation state;
- `work_change_reasons`: explicit lifecycle causes such as height, selected tip, parent set, target/difficulty, mempool or programmable-fee-hook state changes;
- `new_work_notification`: polling guidance;
- `invalidation`: the current selected tip, parent set, target/difficulty, height and token.

The notification contract is deliberately pull-based and bounded. The node retains no per-miner subscriber queue: `max_outstanding_snapshots` is exactly `1`, and miners may poll according to `poll_after_ms`. This prevents reconnecting or slow miners from accumulating unbounded new-work notifications.

## Submit finality and deterministic reconciliation

The v3 `finality` field is one of exactly:

- `accepted`
- `rejected`
- `stale`
- `unknown_finality`

`duplicate_block` maps to `accepted` finality because chain membership is authoritative even when the legacy compatibility field `accepted` reports a duplicate outcome.

The node checks chain membership for `block_hash` before any rebroadcast. Reconciliation is additionally bound to a domain-separated SHA3-256 fingerprint of the **complete submitted block material**. A caller that reuses the same `submit_id` / declared `block_hash` with different header or transaction material is rejected fail-closed with `candidate_identity_mismatch`; it cannot inherit a cached or known-block accepted result. If the exact block is already present, the response is `accepted_reconciled`. Within a process, completed submit responses are retained in a bounded reconciliation registry keyed by `submit_id` plus the exact-candidate fingerprint; replaying the same candidate returns the cached finality with `reconciled=true` and does not rebroadcast it. An `unknown_finality` replay therefore reconciles chain state first instead of blindly resubmitting.

Because the external `template_id` embeds the protocol fingerprint and then the lower-layer template ID after `v3:`, reconnect/restart does not require a transient map merely to recover template identity. Activated protocol bindings still obey the lower-layer Task 28 identity rules; a miner must refresh work when that lower layer explicitly requires a fresh binding.

## Resource bounds

- maximum concurrent v3 submits: 64;
- maximum cached job observations: 4096;
- maximum cached submit reconciliation entries: 4096;
- maximum outstanding new-work notification snapshots per polling request: 1.

When the submit concurrency bound is reached, the response is a deterministic `submit_overloaded` rejection and the miner may retry the same `submit_id`.

## Template-to-submit telemetry

Template issuance records `external_mining_v3_job_issued` runtime events. Submit completion records `external_mining_v3_submit` with `submit_id`, `job_id`, `template_id`, `block_hash`, finality and `template_to_submit_ms` when the issuing job is still present in the bounded registry.

## Programmable-fee inclusion hook

The v3 template response publishes `programmable_fee_inclusion_hook` with the contract activation state and freezes the ordering policy as:

```text
topological-first-seen-with-txid-tiebreak-v1
```

Contract activation does not switch the mining RPC to a non-deterministic inclusion order; the hook's activation behavior is `preserve-ordering-policy`.

## Compatibility

The facade delegates actual block-template construction, protocol activation identity, PoW evaluation, atomic acceptance, persistence and P2P broadcast to the already-existing Task 28/29 handlers. This keeps consensus behavior out of the v3 wire-contract layer.

Legacy request JSON remains valid. The template ID returned by v3 must be submitted unchanged; the facade removes only the `v3:` transport prefix before handing the request to the lower protocol layer.

## Completion evidence

Focused tests are named with the `task37_` prefix and cover:

- versioned template ID round-trip;
- golden job/submit identity vectors;
- finality-state freeze;
- bounded reconciliation storage;
- retained legacy template request compatibility;
- selected-tip / parent / target / mempool invalidation reasons;
- deterministic work tokens;
- strict one-snapshot notification bounds.

CI entry point: `.github/workflows/task37-mining-protocol-v3.yml`.

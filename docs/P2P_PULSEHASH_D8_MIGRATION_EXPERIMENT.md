# Experimental GetBlock/recovery D=8 migration

Prepared on 2026-12-25 against `a06b2bb32eda89bee7f462090ae669f362e5fc47`,
after #1845. Context: [#1628 migration boundary](https://github.com/AuriaLABS/PulseDAG/issues/1628#issuecomment-8061590320).

The two historical P2P header-proof calls now share an explicit staging
adapter. `pulsedag-p2p/pulsehash-study` exposes separate authenticated D=8
entry points. It is off by default. Existing callers retain the historical
adapter; this patch does **not** declare complete KHeavyHash withdrawal.
No wire flag, automatic algorithm detection or failure fallback selects D=8.

| Phase | Checks | Authority |
| --- | --- | --- |
| Correlation | Same Noise peer, real outbound ticket, request/hash/chain, expiry, one-shot consumption | Transport only |
| D=8 staging | Local authenticated startup binding, sealed non-genesis header, hybrid witness/reward framing and budgets, canonical bits, digest against claimed bits | Untrusted body; parents may be absent |
| D=8 preflight | Complete local ancestry, derived selected parent and D=8 target on all branches, trusted clock, both spend signatures, eligible-only hybrid monetary/root replay | Read-only diagnostic report |
| Authoritative admission | Independently accepted parents, current generation, full applicable monetary/finality/checkpoint policy, atomic store commit under the writer lock | Still belongs to the daemon/store authority; not implemented or activated here |

`ready_for_consensus` remains a scheduling API. Neither it nor a successful
preflight increments accepted membership. `consensus_committed` still requires
an independent accepted-store lookup. Never implement that lookup using the
staging cache or a preflight result.

## Explicit experimental entry points

- `validate/decode/encode_native_v3_getblock_d8_candidate_response` require an
  `AuthenticatedD8Startup` obtained using both locally pinned authority keys.
- `NativeV3GetBlockCorrelationBookV1::complete_d8_from_noise` retains the same
  authenticated ticket consumption as the historical decoder.
- `NativeV3SyncRecovery::new_d8` binds one recovery instance to that local
  identity and canonical genesis timestamp. Its recursive parent fetching,
  eviction/defer logic, retries and header-first scheduling share the existing
  bounded planner. Header-first D=8 scheduling replays every reachable branch
  without invoking the historical topological proof adapter.
- `preflight_d8_staged_candidate` takes complete **local accepted ancestry**,
  never remote asserted accepted rows, opening coins, selection or target.
  Hold the accepted-state writer lock across obtaining that context and any
  later independent authoritative transition. Re-run after generation changes.

The existing Noise controller and accepted-store server are not switched to
these entry points. No daemon startup path, live codec, monetary writer,
consensus activation flag or genesis configuration changes in this patch.

## Bounds and recovery

The existing 2 MiB response/body-frame cap, 256 tracked hashes, 64 staged bodies,
32 MiB staging cap, 32 global / 4 per-peer inflight requests, 8-second ticket
lifetime and five retries remain. Hybrid budgets are the existing provisional
PQ-10 study values; this patch does not freeze public consensus limits.

The additional short review is limited to 32 non-genesis headers including the
candidate, with a complete zero-issuance pre-maturity body replay and aggregate
byte checks before cloning. It rejects missing, duplicate, foreign, oversized
or inconsistent context. It never truncates a long history to fit.

This is **not** the maturity journal. Its `ReplayCommitments`
(chain/genesis/history/order/generation), retained nonce binding, bounded replay
and writer serialization stay untouched. A restart must authenticate the local
D=8 pin again, reconstruct local ancestry and recheck staged bytes. No staging
receipt or preflight result is serialized as admission authority.

## Verification

```sh
cargo test --locked -p pulsedag-p2p --features pulsehash-study --test native_v3_pulsehash_d8_staging
cargo test --locked -p pulsedag-p2p --features pulsehash-study --lib native_v3_
cargo test --locked -p pulsedag-p2p --no-default-features --lib native_v3_
cargo test --locked -p pulsedag-p2p --features pulsehash-study --test native_v3_noise_pull_controller_real_swarm
cargo clippy --locked -p pulsedag-p2p --features pulsehash-study --test native_v3_pulsehash_d8_staging --no-deps -- -D warnings
cargo fmt --all -- --check
```

The new tests exercise pin components, foreign identity, Noise correlation,
child-before-parent recovery, claimed/expected target separation, old-only work,
both spend signatures after recommitment, monetary provenance, state roots,
reopened staging/local-context files, multiparent side branches and limits.
The Swarm regression exercises the existing historical controller; it is not
evidence of an activated D=8 runtime. The file reopen test is not a RocksDB or
maturity-journal restart test. Require fresh exact-head x86-64/ARM64 CI and
review before any integration. Public NO-GO; monetary mining OFF.

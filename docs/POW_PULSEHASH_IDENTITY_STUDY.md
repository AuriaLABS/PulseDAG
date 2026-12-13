# PulseHash pre-genesis identity study

Research only, not a network freeze or protocol selection. The existing native-v3 zero-allocation genesis constructor is deterministic and **unmined** (nonce zero). Do not introduce a mined genesis or use the final genesis hash as its own input. Current header-v3 accepts 1–128 graphic ASCII chain-ID bytes; the tightened candidate and study labels accept the narrower intersection below. Generic consumers retain their own bounds.

## Proposed acyclic study

1. Choose a study network label (1–64 ASCII bytes matching `[A-Za-z0-9._:-]+`), exact approved algorithm specification digest (32 bytes), and digest of independently canonicalized pre-genesis consensus configuration (32 bytes). Configuration must exclude derived chain ID, final genesis hash, post-genesis outputs and recursive signatures/commitments. The experiment below binds a closed subset. Production configuration and approval authority remain open.
2. Build the deterministic dormant genesis recipe under the study network label, with frozen timestamp, roots, zero nonce, zero issuance. Serialize the full canonical header under that label; use the bytes as the recipe (1–8192 bytes).
3. Derive a provisional effective chain domain: lowercase hex SHA256(LP("PulseDAG/PulseHash/pre-genesis-study/v1") || LP(label) || algorithm_digest || config_digest || LP(recipe)), where LP is u32 little-endian length plus bytes. The 64-byte ASCII result fits both existing bounds.
4. Construct the actual dormant genesis under that derived domain. Freeze its separately computed hash and compare the entire independent trusted manifest on restore. Existing PoW/header domain can use this effective ID in future only after all consumers, configuration authority, signing/P2P/storage and ancestry checks are audited and explicitly approved.

The final hash is an output, never a precommit input. A foreign genesis or configuration cannot be accepted merely because its PoW happens to meet the target. Ancestry and authenticated local identity remain required. This is a study of one possible design; no network IDs or configuration values are frozen, no integration or change to runtime code.

## Evidence

Five synthetic framing vectors independently generated with Python hashlib, plus Rust tests on the actual dormant genesis constructor varying network label, algorithm digest, config digest and nanosecond timestamp. Test-only dummy digest values are not real algorithm/config identities. The synthetic pins are retained as framing regression checks.

## Prior round-count results

#1705: 6/6 observed workflows successful. [Cross-check 49102065506](https://github.com/AuriaLABS/PulseDAG/actions/runs/49102065506), x86-64 job 151042242075 and ARM64 job 151042242270 each passed 13 Rust tests, ten paired JS rows and three KATs. Same-crate Turbo12/SHAKE24 medians (ns/hash, ns/header): x86-64 630.8/1094.3, 1091.7/1892.6; ARM64 687.0/1138.6, 1175.0/1981.4. No physical energy measurements or cryptographic security proof.

## Candidate identity profile 1

Base for the consumer review is #1706 at `894f508f924b73e78dabd66d1b81849426606a7c`.
This profile only exercises the matrix v1.1 candidate. Changing the algorithm or a rule
requires a new reviewed profile and regenerated vectors.

- The study spec digest is SHA-256 of the entire ASCII [profile](fixtures/pulsehash_v1_1_study_spec.txt)
  with CRLF converted to LF, including the final LF. No Unicode normalization or trimming.
  The text is an experimental commitment to rules. It confers no authority on its own.
- The config digest is SHA-256 over 70 bytes. Start with the literal ASCII
  `PulseDAG/PulseHash/config-study/v1` without a terminator. Append the following
  unsigned little-endian fields in order. Never hash JSON, the derived ID, the final
  genesis, a signature or a manifest containing those outputs.
- All existing raw matrix-vector labels are retained. The effective ID in the header,
  matrix, transaction binding and restore tests is the derived lowercase hex value.
  Accepting a label in this diagnostic API does not authorize a network.

| Field | Bytes | Study value |
| --- | ---: | --- |
| Header version | 4 | 3 |
| Minimum target bits | 4 | `0x01010000` |
| PoW limit bits | 4 | `0x207fffff` |
| Cadence in ns | 8 | 500000000 |
| Retarget window in samples | 4 | 20 |
| Maximum future drift in ns | 8 | 1000000000 |
| Trial GHOSTDAG K | 4 | 3 and 4, synthetic only |

K is constrained by the existing local trial budget of 128. No production value follows
from this study. Admission, economic rules, ordering, retarget rounding and activation
policy revisions still need authoritative commitments before any network freeze.

## Evidence and scope

Run `python3 scripts/pulsehash_identity_study.py` and
`cargo test --locked -p pulsedag-core --lib pow_pulsehash_v1`.
The Python generator recomputes the empty roots and native genesis using the independent
header encoder. Rust uses the dormant constructor, transaction binding and restore verifier.
The [fixture](fixtures/pulsehash_v1_1_identity_vectors.json) changes label, K and time by
one nanosecond independently. The other five framing pins include a spec change.
Matrix setup is capped at 16 draws in both implementations. Python forces a last-draw
success and exhaustion with injected rank results. These are control-flow tests.

Three first-child probes meet their **declared** target under the same local ID. Compare
the template and direct digest, then check the parent against the local genesis-only DAG
and the bits against the selected-parent window. Foreign ancestry fails even with valid
work. A harder target than requested still fails exact expected-bits equality. This test
does not insert children or authorize transactions, rewards, or persisted blocks.

## Consumers to migrate together after selection

| Surface under review | Current constraint or dependency | Required follow-up |
| --- | --- | --- |
| Core `header_v3`, `tx_v3`, wallet `hybrid_signing` | Header accepts 128 graphic ASCII bytes. Signing binding accepts 64 bytes and a nonzero genesis hash. Wallet checks the chain. | Pin the same effective ID and genesis at wallet and node startup. Test real signatures and reset-network replay. |
| Core `native_v3_checkpoint_external_signature` | Claim permits 128 bytes and hybrid payload 64, both use the narrower alphabet above. | Compare local identity and authenticated checkpoint ancestry before restore. |
| P2P `native_v3_sync_recovery_v1`, `native_v3_getblock_candidate_v1` | Recovery caps IDs at 96 bytes and reconstructs genesis. GetBlock checks the expected chain and calls the existing PoW verifier. | Reject foreign genesis before staging. Test partial history and branch substitution. |
| Storage `native_header_v3`, `native_envelope_v3` | Trusted genesis and existing proof checks are separate. | Bind format and seals to the approved profile. Replay and recover at least 32 new-work blocks. |
| Core `native_parent_dag_context_v3`, `native_ghostdag_policy_candidate_v3`, `native_gd08_order_kernel_v3` | Non-genesis ancestry still requires KHeavyHash. The trial uses checked 512-bit blue work and zero genesis work. | Verify every reachable side parent before crediting floor(2^256/(T+1)). Rebuild selection, order, mixed-target and tie fixtures. |
| Core `retarget_context_v3`, `candidate_context_v3`, `pre_nonce_template_v3` | Non-genesis history and candidate checks use the existing verifier. | Switch together to one approved engine, derive the selected window locally, reject bits mismatch before nonce work. |
| Miner `protocol_pow`, core `pow_v3`, daemon `startup_protocol` | The current engine and startup gates remain intact. | Bind CPU jobs, stale-job invalidation, RPC and daemon checks to the same approved profile. Retire old GPU and fallback paths only after validation. |

This is a targeted source review. It does not cover every call site, a signed production
manifest, non-genesis GHOSTDAG integration, or a full RPC and accelerator audit.

## Consumer regression probes

Run the four offline consumer tests with the existing package test jobs or locally.

```sh
cargo test --locked --lib -p pulsedag-core -p pulsedag-wallet -p pulsedag-storage -p pulsedag-p2p pulsehash_identity_
```

All use the same four synthetic identity pins. The tests never open a network or
change a live database. These are separate module checks, with no shared process
or evidence of end-to-end admission.

- **Wallet** signs a two-input transaction through a temporary test session and
  checks both signature components with the core verifier. Changing only the genesis
  or only the effective ID must invalidate authorization. The wallet session checks
  the ID before signing. It accepts the genesis from its caller, so startup must
  independently authenticate that caller-supplied binding before signing.
- **Hybrid checkpoint** binds an Ed25519 and ML-DSA-65 signature to the local pair.
  Swapping either field must fail even when the expected payload is also changed
  without re-signing. A valid signature grants no restore or launch authority.
- **Recovery planner** reconstructs genesis, skips fetching that genesis and rejects
  a mismatched hash or a one-nanosecond shift. This does not fetch peer data.
- **Storage** checks all four bounded genesis record round trips, mismatched timestamps,
  and every ordered pair of distinct identities, including complete replacement of
  external pins. Non-genesis records and the full database remain out of scope.

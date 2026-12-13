# PulseHash pre-genesis identity study

Research only, not a network freeze or protocol selection. The existing native-v3 zero-allocation genesis constructor is deterministic and **unmined** (nonce zero). Do not introduce a mined genesis or use the final genesis hash as its own input. Current header-v3 accepts 1–128 graphic ASCII chain-ID bytes; v1.1 candidate matrix constructor accepts 1–64 bytes and does not yet enforce ASCII. These are distinct bounds, not already harmonized.

## Proposed acyclic study

1. Choose a study network label (1–64 graphic ASCII bytes), exact approved algorithm specification digest (32 bytes), and digest of independently canonicalized pre-genesis consensus configuration (32 bytes). Configuration must exclude derived chain ID, final genesis hash, post-genesis outputs and recursive signatures/commitments. The canonical config schema and digest authority are not implemented here.
2. Build the deterministic dormant genesis recipe under the study network label, with frozen timestamp, roots, zero nonce, zero issuance. Serialize the full canonical header under that label; use the bytes as the recipe (1–8192 bytes).
3. Derive a provisional effective chain domain: lowercase hex SHA256(LP("PulseDAG/PulseHash/pre-genesis-study/v1") || LP(label) || algorithm_digest || config_digest || LP(recipe)), where LP is u32 little-endian length plus bytes. The 64-byte ASCII result fits both existing bounds.
4. Construct the actual dormant genesis under that derived domain. Freeze its separately computed hash and compare the entire independent trusted manifest on restore. Existing PoW/header domain can use this effective ID in future only after all consumers, configuration authority, signing/P2P/storage and ancestry checks are audited and explicitly approved.

The final hash is an output, never a precommit input. A foreign genesis or configuration cannot be accepted merely because its PoW happens to meet the target. Ancestry and authenticated local identity remain required. This is a study of one possible design; no network IDs or configuration values are frozen, no integration or change to runtime code.

## Evidence

Five synthetic framing vectors independently generated with Python hashlib, plus Rust tests on the actual dormant genesis constructor varying network label, algorithm digest, config digest and nanosecond timestamp. Test-only dummy digest values are not real algorithm/config identities. Fresh CI and review pending.

## Prior round-count results

#1705: 6/6 observed workflows successful. [Cross-check 49102065506](https://github.com/AuriaLABS/PulseDAG/actions/runs/49102065506), x86-64 job 151042242075 and ARM64 job 151042242270 each passed 13 Rust tests, ten paired JS rows and three KATs. Same-crate Turbo12/SHAKE24 medians (ns/hash, ns/header): x86-64 630.8/1094.3, 1091.7/1892.6; ARM64 687.0/1138.6, 1175.0/1981.4. No physical energy measurements or cryptographic security proof.

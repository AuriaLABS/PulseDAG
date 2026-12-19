# Native v3 public-testnet identity candidate — proposal

**Status: proposal only; not a frozen identity or runnable manifest.**  
As of 19 December 2026, #1809 records approval of PulseHash matrix v1.1, Q64 work and D=8. It does not freeze the public network identity, production K, runtime activation, artifacts, signing authority or launch. Testnet and mainnet remain **NO-GO**; monetary mining is **OFF** and contracts are **INACTIVE**.

This proposal defines the derivation and acceptance contract so final identity values can be generated once the remaining protocol inputs are frozen. It intentionally contains no launch hashes, keys, bootnode IDs or production K.

## Candidate profile

| Input | Candidate treatment |
| --- | --- |
| Network purpose | A fresh public-testnet-v3 identity, separate from all v1/v2 identities, the four offline PulseHash study identities, and any later mainnet identity. |
| Proof | PulseHash matrix v1.1; Q64 work; D=8. Pin the exact bytes by SHA-256: specification 70347c83b67766b02625b5d289c86b4b654600e40d6f2d925cc3f94eab150783; D=8 work rules aefa0aba21c331ddaa00269f771c4de68d7a646a5543f069f641a5785101eab6. These are input pins, not proof of runtime activation. |
| Monetary authority | GD-08 revision 1 is owner-approved: only selected and blue positions settle, earn accepted fees and advance the 7,200-interval economic clock; red positions are fully validated but do not settle. Bind the exact versioned policy bytes and digest. |
| Genesis | New native-v3, unmined, zero-issuance genesis; nonce zero. It must not inherit v1/v2 state or use a mined-genesis search. |
| GHOSTDAG parameters | Do not freeze K=32, parent count, comparison budget, anticone/merge-set limits or codec bounds from the current integration experiments. #1466 and the public freeze RFC still require a versioned testnet policy, measured resource bounds and independent vectors. |
| Trust and releases | Source revision, exact node/miner/config bytes, release provenance, identity-signing authority, bootnode roster and endpoints are unresolved. Do not invent them. |

## Acyclic derivation

Use a versioned canonical binary preimage, not JSON serialization. Freeze the precise encoder and include its version/domain in the configuration before producing any final digest.

1. Choose the exact public-testnet label and canonical network configuration. The configuration must commit to all consensus-affecting inputs: approved PulseHash specification and work-rule digests, frozen GHOSTDAG rules and K, GD-08 policy, header/transaction codecs, authorization rules, timestamp/cadence and bounds. Exclude derived IDs, final genesis hash, signatures over the manifest, post-genesis outputs and any field that recursively commits to this manifest.
2. Compute config_digest = SHA256(canonical_config_bytes). The bytes need a documented field order, fixed integer widths/endianness, canonical text encoding and an explicit schema/version. Do not hash a map whose serialization order is unspecified.
3. Build the genesis recipe under the fixed network label with its selected positive timestamp, canonical empty-state roots, zero issuance, no parents, zero score/height as required by the frozen v3 header rules, and nonce zero. Serialize it canonically. The recipe is an input and does not contain a derived chain ID or final genesis hash.
4. Derive the effective chain ID exactly once:

   SHA256(LP("PulseDAG/PulseHash/pre-genesis-public-testnet/v1") || LP(network_label) || raw_pow_spec_sha256 || raw_work_rules_sha256 || raw_config_digest || LP(canonical_genesis_recipe))

   LP(x) is a 4-byte unsigned little-endian byte length followed by x. Digest terms are the raw 32-byte values, not their hexadecimal text. The output is lowercase hexadecimal. Use a distinct domain from every study and mainnet identity.
5. Construct the final genesis using that effective chain ID in the v3 header/hash domain and the same frozen recipe fields. Compute its block ID separately from canonical final-header bytes. Store the recipe bytes, derived ID, final header bytes and resulting genesis hash as separate manifest outputs. The genesis hash is never an input to steps 1–4.

Before accepting the recipe, verify the actual v3 constructor's canonical empty roots, genesis score/work/height, timestamp and difficulty fields against the frozen rules. Do not infer these from a study fixture. The present dormant constructor and offline studies do not establish production consensus acceptance.

## Provisional reproducibility manifest

The eventual manifest should have a new, explicit schema version for the complete commitments. The current pulsedag.v3.public-testnet-identity-draft.v1 shape gate is a syntax/local-byte checker: its exact schema has no fields for both approved PulseHash digests, the canonical config bytes/digest, the genesis recipe, the derived effective ID, or an identity-authority public key/signature. It also cannot authenticate source provenance, genesis validity, consensus rules or bootnode control. Do not make a synthetic or placeholder object pass that gate and call it a candidate identity. The gate also requires chain_id to be a pulsedag-public-testnet-v3 namespace string, while the acyclic recipe here yields a 64-character hexadecimal effective ID for the v3 header and signing domain. A future schema must define separate network_label and effective_chain_id fields, state which exact value each node/P2P/wallet API consumes, and validate both; do not overload the current chain_id field or treat the two forms as interchangeable.

The v2 manifest builder should deterministically emit (and the independent verifier should recompute):

- schema/version, UNAPPROVED_DRAFT, network profile and frozen network label;
- exact PulseHash spec and D=8 work-rule digests;
- canonical config bytes or an immutable content-addressed reference, plus its digest;
- genesis recipe bytes/digest, effective chain ID, final canonical genesis header and genesis hash;
- exact versioned consensus/monetary/authorization/codec commitments;
- source commit, reproducible build recipe, node/miner/config artifact digests and separately verified provenance attestations;
- identity authority key identifier and signature over a domain-separated canonical manifest payload (keys supplied and independently pinned by the operator; none are proposed here);
- bootnode peer IDs/multiaddrs and endpoint/DNS/TLS ownership evidence (supplied only after operators establish control);
- explicit false values for monetary runtime, admin, contracts, public readiness, readiness clock and legacy fallback; null for any unfrozen mainnet identity.

A self-signed manifest or matching local file hashes are not trust anchors. The operator must pin the authority out of band. Independent Rust and Python implementations must reproduce every canonical byte and digest before any GO review.

## Isolation vectors and required checks

All foreign-network cases below must fail closed before state mutation, signing, mining or broadcast. Run them in local/offline CI against real frozen identities when available; these are test designs, not completed evidence.

| Surface | Positive control | Negative isolation vector and required result |
| --- | --- | --- |
| Node startup / reopen | Exact trusted local testnet manifest, config, genesis and binary provenance match; all commitments recompute. | Change one of network label, PoW digest, config byte, genesis timestamp/root, final genesis, signer, or artifact; reject startup/reopen. Missing trust pin also rejects. |
| Node P2P / sync / checkpoint | Peer advertises the exact testnet chain ID and genesis; ancestry validates under the local profile. | Mainnet, v1/v2, study identity, wrong genesis, wrong config digest, foreign checkpoint or reused persistent peer identity; reject before staging/import. Peer/RPC data never selects the verifier. |
| Proof / template | PulseHash matrix-v1.1 Q64 D=8 template derives exact target from locally validated ancestry. | KHeavyHash proof, alternate PulseHash profile, wrong bits, foreign ancestry, or stale generation/profile job; reject. No fallback or dual admission. |
| Miner | Miner is pinned to the same local manifest and authenticated job; submitted proof rechecks against current accepted generation. | Node/miner manifest mismatch, foreign template, changed profile, replaced job or stale generation; refuse work/submission. |
| Wallet | Pin chain ID and genesis before constructing a spend; D9 signs the chain/genesis-bound payload using both required Ed25519 and ML-DSA-65 components. | Mainnet/study genesis or signing domain, one-field substitution, missing/invalid signature component, or mismatched node identity; reject before signature creation and before broadcast. |
| Applications / contracts | Contract deployment/execution stays disabled for v3. | Any foreign chain/genesis/application/proof domain substitution is rejected; all contract activation requests fail closed. |
| Network inventory | Each testnet bootnode key and endpoint is independently verified and unique. | Duplicate testnet/mainnet peer identity or endpoint ownership mismatch; reject inventory. Prove with independently pinned binary multihashes, not lexical shape alone. |

Also include pairwise mutation vectors proving the testnet and later mainnet have distinct chain IDs, genesis hashes, configuration/consensus digests, signing domains and peer identities. Mainnet is a later independent freeze and is not specified by this proposal.

## Decisions and evidence still required

1. Freeze public GHOSTDAG policy and resource bounds: K, parent/merge-set/anticone/comparison limits, timestamp/difficulty boundary rules, protocol bytes and deterministic overflow/error behavior. K=32 and eight parents are experimental.
2. Freeze every byte of the canonical v3 configuration, including genesis timestamp/difficulty and genesis/state root construction, codecs and GD-08/authorization bindings; then publish independently reproduced vectors.
3. Decide and provision the identity signing authority, independently pin its public keys, and document key custody/rotation/recovery.
4. Build and independently attest the exact node, CPU miner and configuration; verify all production PoW callers, serialized GD-08 writer, replay/recovery and startup guards on that candidate.
5. Establish bootnode operators, keys, multiaddrs, RPC/status/event endpoints and DNS/TLS ownership. Verify identity control and reachability separately.
6. Extend the manifest/verifier for the missing commitments and cryptographic checks. Recompute identity/genesis in Rust and an independent implementation; cover all isolation vectors above.
7. Record exact-candidate evidence and receive separate GO_PUBLIC_TESTNET in #781. Identity freeze alone is not activation or launch approval. Keep mainnet gated by its later independent GO_V3_MAINNET.

**Current result:** method proposed; final identity values intentionally uncomputed. No manifest can yet truthfully pass as an authenticated, reproducible launch identity. No network has been activated.

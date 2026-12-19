# PulseDAG native-v3 wallet guide

**Preparation / no public wallet network yet.** The active target is mandatory hybrid Ed25519 AND ML-DSA-65, chain/genesis-bound bin1 authorization and `pulseq1` addresses. The older v2 CLI remains useful prototype regression evidence; it is not the finished native hybrid wallet. No production custody claim or live transaction broadcast is made.

## Safe development today

- Use local throwaway fixtures and the wallet test suite, not a funded wallet or a public relay.
- Do not use prototype `pulse1` addresses or v2 signed envelopes as native-v3 spends, nor the study genesis or config as a live network identity.
- Never supply private keys, seeds, mnemonics or passwords as command arguments, RPC fields, logs or issue attachments.
- Verify the relevant wallet tests and artifacts in [POW-01 CI](../.github/workflows/pow-pulsehash-candidate.yml) and [custody closeout CI](../.github/workflows/v3-wallet-custody-closeout.yml).

```sh
cargo test --locked -p pulsedag-wallet
cargo test --locked -p pulsedag-wallet --lib pulsehash_d8_wallet_signatures
cargo test --locked -p pulsedag-wallet --features pulsehash-study --lib pulsehash_wallet_requires_authenticated_startup_binding
```

## Target user flow — after authorized testnet GO

1. Obtain the exact verified wallet package and authenticated testnet identity from the launch record. No public binaries or addresses are frozen here.
2. Generate or restore dedicated testnet hybrid key material locally using the reviewed CLI for that candidate. Never reuse mainnet credentials or upload secrets to the node.
3. Back up the encrypted keystore and recovery material separately; verify both key families and the deterministic address/identity recovery before spending.
4. Obtain public `pulseq1` receiving address and validated UTXO data from a trusted identity-bound node/relay. Check network and exact observed protocol fingerprints against trusted pins.
5. Review recipient, amount, fee, change, selected outpoints, authorization suite and explicit high-fee/self-send/spend-all acknowledgments. Sign locally, require both signatures over the same chain-bound message, preserve exact txid and witness identity.
6. Durably reserve selected outpoints before crossing the broadcast boundary. A timeout, generic rejection or absence from retained history does not prove a spend failed. Reconcile against exact authoritative applied occurrence; never blindly rebroadcast or release reserved inputs.
7. For recovery, use the reviewed backup/restore procedure and verify the reconstructed identity. A testnet reset can invalidate all prior balances and pending state; follow the published reset protocol, never reuse those records on mainnet.

These steps describe acceptance requirements, not available native CLI commands. Do not copy the prototype commands as a production procedure. Record verified actual CLI syntax and tests in this guide when the integrated native candidate exists.

## Release wallet acceptance

- Hybrid signature and address vectors, malformed inputs, downgrade and cross-network rejection.
- Exact wallet identity, backup recovery, encryption/session fail-closed behavior and no secret-bearing public RPC.
- Native UTXO preview/sign/submit, pending reservation, restart, exact txid/wtxid and authoritative applied-block reconciliation.
- Verified packages and separate testnet/mainnet key/network domains; no automatic transfer of testnet balances.
- Exact-candidate custody and operational evidence (#1046, #1601, #1466). Public testnet coins have no monetary value.

See [PQC design](POST_QUANTUM_CRYPTOGRAPHY.md), [decision register](PQ_DECISIONS.md), [pending transaction contract](WALLET_PENDING_RECONCILIATION.md), and [launch sequence](runbooks/V3_0_0_TESTNET_FIRST_LAUNCH.md). Contracts remain INACTIVE.

# pulsedag-wallet

Wallet and account management for PulseDAG.

**Native-v3 first-network status (2026-12-17):** hybrid Ed25519 AND ML-DSA-65 signing and `pulseq1` foundations are in-tree; public native economic admission and exact-candidate custody acceptance remain pending. The extensive v2 CLI examples below are prototype behavior, not a hybrid public wallet workflow. Do not use legacy `pulse1` addresses, v2 keystores or study identities in the future first public network. See [native wallet guide](../../docs/WALLET_GUIDE_V3.md) and [PQ decision register](../../docs/PQ_DECISIONS.md).

## Purpose

This crate provides:
- **Account structures** for wallet management
- **Serialization** of wallet state (`serde`, `serde_json`)
- **Hex utilities** for address/key encoding
- **Persistence** for encrypted keystores and the versioned pending-transaction journal

## Dependencies

- `pulsedag-core` — core types (transactions, addresses, errors)
- `serde`, `serde_json` — wallet state serialization
- `hex` — address/key encoding

## Key Modules

- `account` — Account metadata and state
- `keys` — Wallet key management (delegates to `pulsedag-crypto`)
- `persistence` — wallet storage interfaces
- `pending` / `pending_persistence` — conservative pending-transaction state and durable generational journal storage
- `errors` — Wallet-specific error types

## Usage Example

```rust
use pulsedag_wallet::Wallet;

let wallet = Wallet::new()?;
let account = wallet.create_account()?;
println!("Address: {}", account.address);
```

## Tests

Run with:
```bash
cargo test -p pulsedag-wallet
```

## Warnings

- **Pending-state evidence is conservative:** absence from retained node history is never proof that a pending transaction failed and never releases its selected outpoints.
- **Key management:** Private keys should be encrypted at rest in production.

## Local wallet application

The `pulsedag-wallet` executable is the local custody/application boundary. It does not require node/admin RPC access and never sends raw private keys, seeds, mnemonics, passwords, decrypted keystore payloads, or `WalletSession` material to a node.

Supported recovery/read-only commands:

- `restore --keystore <path> --network-profile <profile> --chain-id <id>` restores a deterministic v2 seed keystore from BIP-39 material;
- `address --keystore <path> --account <n> --branch <receive|change> --index <n>` derives one public address from an unlocked deterministic v2 keystore;
- `watch-export --keystore <path> --account <n> --receive-count <n> --change-count <n>` emits the bounded public watch-only manifest;
- `watch-import --manifest <path>` validates/imports a public watch-only manifest and reports public metadata only; it has no signing capability;
- `backup-verify --keystore <path> --manifest <path>` unlocks the encrypted wallet, requires the user to re-supply the recovery mnemonic plus optional BIP-39 passphrase through stdin, proves that recovery material derives the authenticated wallet anchor, verifies the public watch-only manifest against the unlocked deterministic seed/network, then creates the secret-free signed sidecar `<keystore>.backup-verified.json`;
`restore` deliberately reports `initialization_state="backup_verification_required"` after publishing the encrypted keystore. That result is **not** a production-readiness confirmation. `backup-verify` only reaches `backup_verified` after independently deriving `account 0 / receive 0` from the re-entered recovery material and matching it to the authenticated keystore anchor. It then signs a versioned receipt with that deterministic wallet anchor over the wallet network identity, anchor address, verified-manifest checksum and account. `tx-preview` and `tx-sign` both require that persisted receipt and verify its Ed25519 signature against the authenticated keystore identity before any spend authorization. Missing, malformed, cross-network, wrong-anchor or tampered receipts fail closed. Re-running `backup-verify` is idempotent only for the exact same verified receipt; replacing the initialized backup proof requires deliberate removal of the sidecar followed by a fresh successful verification, never a silent overwrite.
- `balance --manifest <path> --branch <receive|change> --index <n> --relay <origin>` selects a public address from a validated watch-only manifest, verifies the relay network identity and explorer surface, then returns its confirmed balance metadata;
- `utxos --manifest <path> --branch <receive|change> --index <n> --relay <origin>` performs the same fail-closed network/surface checks and returns the selected public address's validated UTXO set.

A companion public-only binary, `pulsedag-wallet-history`, exposes retained-node address activity without unlocking custody material:

- `pulsedag-wallet-history --manifest <path> --branch <receive|change> --index <n> --relay <origin> [--limit <1..100>] [--offset <n>]` verifies the watch-only manifest and relay network identity, requires the advertised canonical `/address/:address/activity` explorer endpoint, validates pagination and transaction-state coherence, and emits a machine-readable `history_scope="retained_node_history"` result. This is intentionally not a claim of complete history after deep pruning; durable pruned-history indexing remains separate work.

Supported transaction commands:

- `tx-preview --keystore <path> --pending-journal <dir> --utxos-file <path> --relay <origin> --protocol-fingerprint <sha256> --network-profile <profile> --chain-id <id> --to <address> --amount <n> --fee <n> --max-fee <n> --max-fee-bps <n> --max-inputs <n> --high-fee-threshold <n> --high-fee-bps-threshold <n> --ack-self-send <true|false> --ack-spend-all <true|false> --ack-high-fee <true|false> --account <n> --branch <receive|change> --index <n>` unlocks only long enough to derive the selected public signer, verifies the expected network identity, validates a local address-UTXO snapshot, builds the existing deterministic safe-review plan, requires a canonical lowercase expected protocol fingerprint supplied from trusted launch/package configuration, fetches the relay's exact persisted activated protocol identity from `/status`, requires the observed fingerprint to equal that trusted pin, binds the plan to the full identity, upgrades the transaction to chain-bound protocol v2, then checks the selected outpoints against the durable pending journal before emitting the canonical `WalletReviewSummary` plus unsigned plan. The complete observed funding snapshot is preserved for spend-all classification; reserved UTXOs are not silently pre-filtered before planning. The three acknowledgement values are explicit, non-secret review decisions: self-send, actual complete-snapshot spend-all, and a fee strictly above either persisted warning threshold fail closed unless the corresponding persisted acknowledgement is `true`. `--max-fee`, `--max-fee-bps`, and `--max-inputs` remain absolute hard caps and cannot be overridden by any acknowledgement;
- `tx-sign --keystore <path> --pending-journal <dir> --plan <path> --account <n> --branch <receive|change> --index <n>` is offline with respect to protocol discovery: it validates the imported unsigned plan and its persisted activated-v2 identity/fingerprint, refuses non-deterministic/manual nonce policy, recomputes and revalidates persisted self-send/spend-all/high-fee facts and acknowledgements, acquires the same pending-journal lock before signing, rejects conflicting reservations, signs the exact `PulseDAG:unsigned-tx:v2` chain-bound bytes through the bounded `WalletSession` deterministic child, then durably reserves the exact v2 txid, sender and selected outpoints before emitting the signed relay envelope with the protocol binding preserved;
- `tx-broadcast --signed <path> --pending-journal <dir> --relay <origin>` validates the secret-free signed envelope and its chain-bound v2 txid, completes relay URL/`/release` preflight, refetches the exact activated protocol identity from `/status`, requires identity + fingerprint equality with the signed binding, and only then crosses the submission boundary. It then requires an exact `signed` journal record matching final txid, sender and transaction input outpoints, durably persists `submission_started`, and only then calls `POST /api/v1/tx/submit`. Relay acceptance is persisted as `relay_accepted`; an explicit generic rejection is persisted as `relay_rejected`; any transport/read/malformed-response failure after submission begins is persisted as `submission_outcome_unknown`. A record already at `submission_started` or any later state cannot be blindly rebroadcast by this command.

When `tx-preview` or `tx-sign` encounters a selected outpoint that is already reserved by a pending transaction, the command exits non-zero and emits one JSON line to stderr with the stable shape `{"ok":false,"error":{"code":"PENDING_UTXO_RESERVED","message":"selected outpoint is reserved by a pending transaction","txid":"<canonical-lowercase-32-byte-hex>","index":<u32>}}`. Other CLI failures retain the existing human-readable stderr format.

A separate public-evidence reconcile binary advances pending state without signing or resubmitting anything:

- `pulsedag-wallet-reconcile --pending-journal <dir> --txid <final-txid> --relay <origin> [--page-size <1..100>] [--max-pages <1..10>]` loads the exact pending transaction and its stored sender/network identity, releases the journal lock while doing bounded public HTTP reads, verifies `/release` network identity plus `explorer_api`, the exact-occurrence semantic `authoritative_address_activity_v2` capability, and `/address/:address/activity`, then scans retained activity from newest to older pages within the explicit budget. A relay that exposes only the generic explorer surface or the older `authoritative_address_activity_v1` txid-level semantic fails closed before its activity can be used as confirmation evidence. New relays may still advertise v1 for backward-compatible read clients, but pending reconciliation requires v2 because only v2 binds confirmation to the applied `(block_hash, txid)` occurrence. Positive exact-txid evidence may promote state to `observed_mempool` or `confirmed`; `confirmed` is the only automatic state here that releases selected-outpoint reservations. `not_observed`, retained-history exhaustion, and page-budget exhaustion are reported but do not change state or release reservations. The journal is reacquired and revalidated before any positive evidence is persisted, making retry/restart reconciliation idempotent and avoiding a journal lock across network I/O.

Wallet unlock sessions are fail-closed across suspend/resume: if wall time resumes at or beyond the unlock deadline, the session is locked before any further private-key or deterministic-child operation. Backward wall-clock discontinuities are treated the same way; callers must unlock again after either condition.

Secrets are never accepted as command-line options. `restore` and `backup-verify` each read three line-framed stdin values: wallet password, recovery mnemonic, then an optional BIP-39 passphrase (blank or absent means none). `address`, `watch-export`, `tx-preview`, and `tx-sign` read one wallet-password line from stdin. `watch-import`, `balance`, `utxos`, `tx-broadcast`, `pulsedag-wallet-history`, and `pulsedag-wallet-reconcile` consume no secret.

Local JSON inputs are bounded to 4 MiB before parsing. Transaction-plan import re-runs structural validation and the official CLI signs only `DeterministicPlanV1`; low-level `ExplicitCallerProvidedV1` remains available only as a compatibility/protocol-test API. UTXO snapshots must identify exactly the selected signer address and may not contain entries for another address.

The restore path persists only the encrypted deterministic seed envelope and refuses to overwrite an existing keystore. Mnemonic/passphrase/password/private-key/seed material is not included in JSON output. Transaction preview, signed, broadcast and reconcile outputs contain public transaction metadata only.

`tx-preview`, `tx-sign`, `tx-broadcast`, and `pulsedag-wallet-reconcile` form the supported review -> offline authorization -> durable submission -> public-evidence reconciliation flow. Broadcast and reconcile require HTTPS for non-loopback relays; plain HTTP is accepted only for loopback development. Redirects are disabled and relay responses are bounded. The wallet verifies remote identity before submission or reconciliation and fails closed on network/chain, capability, endpoint, version where applicable, malformed-response or transport mismatch.

Read-only `balance`, `utxos`, `pulsedag-wallet-history`, and `pulsedag-wallet-reconcile` use the same public transport-hardening model and never unlock custody material. Reconcile differs from ordinary history browsing because its query identity comes from the durable pending journal's exact final txid, sender and network rather than from caller-supplied wallet secrets.

The official preview -> sign -> broadcast flow now uses cryptographic Transaction v2 chain binding. `tx-preview` does not trust the relay to choose the activated identity: it requires an externally supplied expected protocol fingerprint and verifies the relay's full persisted identity against that pin before producing a signable plan. The exact UTF-8 `chain_id` is inside consensus signing/txid bytes, while the plan also persists the full activated protocol identity (genesis, transaction/header versions, consensus mode and DAG-ordering identity) plus its fingerprint.

To prevent same-`chain_id` identity substitution, `tx-sign` additionally creates `PulseDAG:wallet-protocol-authorization:v1`: an Ed25519 authorization over the exact protocol fingerprint plus the exact Transaction-v2 signing bytes. `tx-broadcast` reconstructs and verifies that authorization before submission. Replacing genesis/version/order metadata and recomputing only the envelope fingerprint therefore fails cryptographically even if the replacement network reuses the same `chain_id`.

A relay whose persisted identity differs from the signed binding is rejected before submission. Historical Transaction v1 signing remains available only through compatibility/library paths and is not the production v3 wallet authorization path. The production CLI fails closed on an imported unsigned plan or signed envelope that lacks the activated-v2 protocol binding, so legacy v1 cannot be reintroduced by bypassing `tx-preview`.

Retained live history is available through `pulsedag-wallet-history` and is used conservatively by `pulsedag-wallet-reconcile`. Neither surface claims complete history after deep pruning. `tx-preview` continues to consume an explicit bounded UTXO snapshot rather than silently fetching spend inputs during signing preparation.

## Pending journal and state contract

The pending journal is wallet-local, versioned, secret-free and bound to exact `network_profile` + `chain_id`. It stores the final signed txid, sender address, exact selected outpoints, conservative state, and relay-rejection observation text when applicable. It never stores a private key, mnemonic, password, decrypted seed or signing session.

The durable store uses an advisory cross-process lock plus immutable generational snapshots and commit markers. Snapshot payloads are bounded and SHA-256-bound; stale generations, cross-network substitution, malformed committed state and digest mismatches fail closed. An orphan snapshot without its commit marker is ignored rather than treated as committed state.

Stable states are `signed`, `submission_started`, `submission_outcome_unknown`, `relay_accepted`, `observed_mempool`, `relay_rejected`, and `confirmed`. Every state except `confirmed` retains the selected-outpoint reservation. In particular, generic public `TX_REJECTED` is only an observation under the current API and is not proof that an earlier submission could not have propagated. A later positive mempool/confirmed observation can therefore strengthen a rejected or unknown record. Retained-history absence is likewise never terminal evidence.

`confirmed` records are terminal reservation state rather than permanent transaction history. The exact confirmed txid remains available for its terminal same-txid check until a genuinely new reservation is appended; when that happens, older `confirmed` entries may be pruned before the new pending record is stored. Active/reserving states are never pruned by this maintenance step.

`submission_started` is intentionally non-idempotent as a submission boundary: `signed -> submission_started` may occur only once. A crash after that durable transition must be treated as unresolved; neither restart nor reconcile automatically resubmits the signed transaction.

## Broadcast boundary

Wallet custody and signing stay local to the wallet boundary. The public node/relay does not receive a private key, mnemonic, seed, wallet password, decrypted keystore payload, or `WalletSession` in order to broadcast a payment.

Before `tx-broadcast` submits anything, it parses and validates the signed envelope, constructs and validates the relay origin/client, fetches the public `/release` identity, requires the signed envelope's `network_profile` and `chain_id`, the `signed_transaction_relay` capability, the `signed-transaction-relay-v1` version and the canonical submit endpoint, and serializes the relay body. It then validates the exact pending-journal binding and durably commits `submission_started`. Only after that durable commit can `submit_prepared` begin the `POST /api/v1/tx/submit` operation.

That endpoint remains a transaction-admission boundary only: it does not build the transaction, choose inputs or fees, create nonce policy, or sign on the caller's behalf.

The unversioned `/tx/submit` compatibility path is not part of the `PublicSafe` wallet contract. Transaction nonce/replay/RBF and consensus signing-domain semantics remain a separate protocol decision tracked by #821.

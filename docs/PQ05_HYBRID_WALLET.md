# PQ-05 hybrid wallet (proposal)

Status: **decisions W1-W7 accepted by owner delegation (2026-12-04, #1601) / not frozen / not consensus-activated**

Tracking: #1601 (PQ-05). Depends on PQ-02 (#1605), PQ-03 (#1606) and the PQ-04
proposal (#1608).

PQ-05 asks for a hybrid wallet with separated derivation, an encrypted keystore,
zeroization, backup/restore and address validation. `crates/pulsedag-wallet`
already provides most of that **for Ed25519 only**. This proposal extends it to
hybrid Ed25519 + ML-DSA-65 keys without changing the existing keystore
encryption and without touching legacy `pulse1` behaviour.

## 1. What already exists

| Area | Current state |
|---|---|
| Encrypted keystore | Argon2id (64 MiB, 3 passes default; bounded ranges) + XChaCha20-Poly1305 with domain-separated AAD. v1 stores a raw Ed25519 secret; **v2 stores the normalized 64-byte BIP-39 seed**. |
| Derivation | SLIP-0010 Ed25519, all hardened: `m/PULS'/1'/net0'/net1'/net2'/net3'/account'/branch'/index'`. Network components come from a SHA-256 network-domain digest. |
| Mnemonic | 24 words, BIP-39 with optional passphrase; mnemonic not persisted after initialization. |
| Backup | Backup verification receipts, manifest checksums, watch-only manifests. |
| Node | Raw-key wallet RPC removed; signing is local only. |

## 2. Proposed decisions

### W1. Hybrid keys only from seed keystores (v2)

A hybrid key pair is derived from the BIP-39 seed. Keystore v1 holds only a raw
Ed25519 secret and **cannot produce a hybrid key**. v1 wallets stay
`pulse1`/Ed25519-only; users move to hybrid by creating a seed wallet.

The keystore encryption format does not change. No ML-DSA secret is stored: it
is re-derived from the seed on unlock and wiped after use.

### W2. Separated derivation: two independent trees from the seed

```
ed25519 child = SLIP-0010(master key "ed25519 seed", seed, path P)
ml-dsa seed ξ = HMAC-SHA512 hardened chain(master key "PulseDAG ml-dsa-65 seed v1", seed, path P)[0..32]
ml-dsa keys   = ML-DSA-65.KeyGen_internal(ξ)
path P        = m/PULS'/2'/net0'/net1'/net2'/net3'/account'/branch'/index'
```

- **Never derive ML-DSA material from Ed25519 material.** A quantum adversary can
  recover the Ed25519 scalar from a public key. If the ML-DSA key depended on it,
  both components would fall together and the hybrid would give no
  post-quantum protection. Distinct HMAC master keys make the two trees
  independent under the PRF assumption on HMAC-SHA512.
- The ML-DSA chain reuses the SLIP-0010 hardened child function
  (`HMAC-SHA512(chain_code, 0x00 || key || ser32(i))`) only as a PRF chain; ML-DSA
  has no algebraic derivation.
- **Path version `2'`** (legacy uses `1'`): the Ed25519 half of a hybrid key is
  never the same key as a legacy `pulse1` key, so no key signs under both the v2
  and v3 domains.

Golden vectors: a fixed mnemonic and passphrase must produce fixed Ed25519 public
keys, ML-DSA-65 public keys and `pulseq1` addresses for several
`(account, branch, index)` values.

### W3. Signing

- The wallet signs only `signing_message_v3` bytes (PQ-04 D1). There is no API to
  sign arbitrary bytes with a hybrid key.
- ML-DSA-65 uses **hedged** signing with 32 bytes from the OS RNG. If the RNG
  fails, signing is refused. Deterministic (zero-`rnd`) signing is for tests and
  golden vectors only.
- This needs an OS-RNG signing entry point in `pulsedag-crypto`, deferred from
  PQ-02.
- Ed25519 and ML-DSA signatures are produced over identical bytes and emitted as
  the `pqc1` signature envelope.

### W4. Zeroization

- The 32-byte ξ, the 4,032-byte ML-DSA secret key, Ed25519 secrets and all HMAC
  chain intermediates are held in `Zeroizing` buffers and wiped on drop.
- Secret types do not implement `Debug`/`Display` with contents (existing wallet
  redaction pattern).
- Documented limit, as in PQ-02: Rust cannot guarantee that by-value copies made
  by the compiler or across a dependency boundary are erased.

### W5. Backup and restore

- Backup remains the 24-word mnemonic plus optional passphrase. It restores both
  trees, so no extra ML-DSA backup material exists.
- Backup verification receipts gain a hybrid anchor: the `pqc1` public-key
  envelope and its `pulseq1` address. Verification re-derives both and compares.
- Watch-only manifests carry the hybrid public-key envelope. The wallet checks
  that `address_from_hybrid_public_key_v1(envelope)` equals the stated address.

#### W5 detail: hybrid backup verification receipt v2 (proposed 2026-12-06, implemented in #1641)

The v1 receipt stays as it is: Ed25519 over `PulseDAG:wallet-backup-verification:v1`,
still verified, never upgraded in place. The v2 receipt is a separate record, file and
domain.

- **Signer:** the hybrid anchor, i.e. account 0, receive branch, index 0 of the
  version 2' tree. Its `pqc1` envelope and `pulseq1` address appear in the receipt.
  Keystore v1 wallets cannot produce v2 receipts (`WrongSecretKind`).
- **Fields:** `format`, `version = 2`, `network_profile`, `chain_id`,
  `wallet_anchor_address` (the v1 identity anchor, which binds the receipt to the
  identity the recovery proof checks),
  `hybrid_anchor_public_key` (the `pqc1` envelope), `hybrid_anchor_address`
  (`pulseq1`), `manifest_checksum_hex` (watch-only v2 manifest), `manifest_account`,
  `recovery_proof_version`, `signature` (`pqc1` hybrid signature envelope).
  `deny_unknown_fields`.
- **Message:** u32 BE length-prefixed domain `PulseDAG:wallet-backup-verification:v2`,
  then `version`, `network_profile`, `chain_id`, `wallet_anchor_address`,
  `hybrid_anchor_public_key`,
  `hybrid_anchor_address`, checksum, account and proof version, with the same
  framing as v1. Transaction preimages start with u32 LE `28` followed by
  `PulseDAG:unsigned-tx:v3:bin1`, whose first four bytes differ, so no receipt
  message is a transaction message (and vice versa).
- **Signing API (crypto):** `sign_domain_message_hybrid_v1(domain, payload, ...)`
  where `domain` is a **closed enum** whose only variant today is
  `WalletBackupVerificationV2`. The function builds `lp(domain) || payload` itself, so
  it cannot sign transaction or reward bytes. It reuses the transaction signer core:
  hedged ML-DSA-65 with 32 fresh OS-RNG bytes (refused if the RNG fails), RFC 8032
  Ed25519, empty FIPS context (D1), and sign-then-verify against the stated envelope.
- **Verification (no secrets):** the envelope must decode; the address must equal
  `address_from_hybrid_public_key_v1(envelope)` and the expected wallet identity's
  hybrid anchor; and `verify_hybrid` (Ed25519 `verify_strict` AND ML-DSA-65) must
  pass over the rebuilt message. Any failure rejects the receipt. Nothing falls back
  to v1.
- **Storage:** its own file next to the v1 receipt, with the same atomic,
  non-overwriting write and the same 16 KiB read cap (a v2 receipt is about 7.5 KiB).

### W6. Address validation

The wallet accepts a `pulseq1` address only if it is exactly `pulseq1` followed by
64 lowercase hex characters. When the public-key envelope is known, the address
must re-derive from it.

**Decision (W6):** `pulseq1` addresses use **Bech32m** (BIP-350):

- human-readable part `pulseq`, separator `1`, lowercase only;
- data = version symbol `0` followed by the 32-byte SHA3-256 address digest
  (unchanged derivation from `PQ_ADDRESS_DOMAIN_V1`), converted to 5-bit groups;
- Bech32m checksum (constant `0x2bc830a3`), which detects any error affecting up
  to 4 characters;
- implemented in-repo and validated against the official BIP-350 vectors, so no
  new dependency enters the shared lockfile.

Mixed-case or uppercase input, wrong HRP, wrong version, wrong length and bad
checksum are rejected. Legacy `pulse1` addresses are unchanged.

### W7. Keystore metadata

No new secret format. The wallet manifest records the derivation scheme
(`hybrid-v1`, path version `2'`) so restore and watch-only tools know which tree
to rebuild. A manifest without it stays legacy Ed25519.

## 3. Tests to add when implementing

- Golden derivation vectors (W2), including a passphrase case.
- Independence: Ed25519 and ML-DSA children for the same path are unrelated;
  changing the ML-DSA master label changes only ML-DSA keys.
- Legacy separation: hybrid Ed25519 child at path `2'` differs from the legacy
  child at `1'`.
- Restore round trip: mnemonic → keystore v2 → unlock → same hybrid addresses.
- Signing refuses non-v3 messages and RNG failure.
- Address validation: wrong prefix, uppercase hex, wrong length, mismatched
  envelope.
- No secret bytes in `Debug` output.

## 4. Non-goals

No change to keystore encryption, KDF parameters, legacy `pulse1` paths or node
RPC. No network activation, monetary mining or contracts.

TESTNET NO-GO · MAINNET NO-GO · CONTRACTS INACTIVE.

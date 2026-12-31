# PulseHash K=32 settlement rehearsal

This offline case connects GHOSTDAG ordering to the first signed spend and
a two-entry RocksDB journal. The historical K=3 comparison runs separately.
The integration chain has zero opening issuance and a fixed prefix. No
public genesis, finality, live RPC route or monetary mining is enabled.

## Rules under test

The [fixture](fixtures/pulsehash_v1_1_k32_settlement.json) pins the chain,
genesis, selected parent, ordered roles, five red IDs, signed transaction,
rolling transcript digest and three settlement boundaries. The identity
incorporates the matrix algorithm, Q64 work, the D=8 rules that count blue blocks, eligible-only
accounting, K=32, eight parents, 128 headers including genesis, and 7,200
economic intervals. The Python generator derives these commitments from
the source rules. Rust checks the exact chain and genesis and refuses the
all-envelope hypothesis for this profile.

Every block is dated by its blue score, 500 ms for each position. The join merges 30 blue
blocks and is dated 31 positions after its parent, so the target stays constant only under a
rule that counts them. Python checks this for each block.

Eight separate five-block arms reach one join at height 6. Six selected
positions including the join and 30 merge blues earn 13,186,688,303 atoms
in aggregate. Five reds still require valid proofs and bodies, yet get no
ordinal, subsidy, fee or outpoint. Reversing header arrival preserves the
result. A ninth parent, a foreign genesis and a 129th header fail.
The graph is bounded only during fork reconstruction. The continuation
replays single-parent bodies in order, deriving the target from selected
history. The complete exchange contains 7,207 non-genesis bodies.

| Economic position | Height | Spendable atoms | Reserved atoms | Fees included in reserve |
| --- | --- | --- | --- | --- |
| 7,200 | 7,170 | 0 | 2,637,337,660,648 | 0 |
| 7,201 | 7,171 | 366,296,897 | 2,637,337,660,649 | 0 |
| 7,202 | 7,172 | 732,593,793 | 2,637,337,660,650 | 1 |

The reward at position 1 is released after processing position 7,201.
The next block spends it and releases the second reward. Recommitting
the witness root and solving a fresh proof makes the early-spend and two
damaged-signature tests reach the actual UTXO and hybrid signature rules.
The final two outputs plus the remaining reserve account for all
2,638,070,254,443 issued atoms.

## Reproduce from the repository root

```bash
set -euo pipefail
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export PULSEDAG_K32_EXCHANGE="$tmp/settlement.json"
python3 -O scripts/pulsehash_k32_settlement.py --exchange "$PULSEDAG_K32_EXCHANGE"
sha256sum "$PULSEDAG_K32_EXCHANGE"
cargo test --locked -p pulsedag-core --lib \
  pow_v3::tests::dedicated_d8_studies_reject_the_generic_check_even_with_valid_work -- --exact
cargo test --locked -p pulsedag-core --features pulsehash-study --lib \
  native_gd08_hybrid_ordinary_trial_v3::pulsehash::settlement_tests::k32_zero_issuance_through_signed_spend -- --ignored --exact
cargo test --locked -p pulsedag-storage --features pulsehash-study --lib \
  pulsehash_history_disk::maturity::tests::k32_settlement_survives_atomic_reopen -- --ignored --exact
python3 scripts/test_pulsehash_d8_loopback.py
```

The expected compact JSON SHA-256 is
`7b29d5be0caaf20ddd902483dff8376bce406b0e658cbd6c6d32c2a7e6dfed5e`.
The exchange consumes a fixed public test signature. Optional `--emit`
regenerates pins using OpenSSL with ML-DSA support and public test seeds.
Never use these keys for funds.

Each HTTP job uses a fresh loopback server and a separate CPU miner.
At positions 7,201 and 7,202, nonces 3 and 5 respectively meet the legacy
target and fail PulseHash. The worker expects HTTP 422 for each before
submitting the valid solution. Two identical submissions must yield one
receipt and one conflict. The acknowledged tip must match the independent
Python block and a fresh database replay.

The storage test passes every non-genesis body through the strict
PulseHash hybrid restore frame before replay and checks the round trip
byte for byte. It uses the locally pinned constant target for this 500 ms
fixture. The monetary replay independently derives difficulty from history.
The two legacy-only solutions are rehashed before testing restore. The
PulseHash frame must reject their proofs, and neither historical header
nor historical envelope restore can import them. The journal separately
checks stale recovery, a forged body and a deleted membership row.

### Same transaction on competing branches

The K=32 storage test signs the same spend again with the public test
ML-DSA-65 seed and a different fixed signing input. It keeps the Ed25519
signature and signing message. The transaction ID must remain stable while
the witness ID and witness root change. Two newly solved sibling headers
put the alternate witness on either side of the original block ID.

Each run spends the released coin at position 7,202, reopens the journal,
then switches to the lower-ID sibling of equal work. Either witness can
win. Both runs must retain the exact two live outputs, the same state root
and one atom of fees. The tip, stored body and publication generation must
change. Pairing the winning header with the displaced witness must fail
both before publication and after an on-disk body substitution. This is a
single terminal switch on a fixed prefix. It does not cover simultaneous
inclusion in a larger merge set.

Rust checks both block IDs against the independent Python vector. The
vector's `root` field is the witness root. To regenerate with OpenSSL 3.5
and its ML-DSA test entropy option, use the public test seed only.

```bash
set -euo pipefail
python3 -O scripts/pulsehash_k32_settlement.py --emit-witness | \
  cmp - docs/fixtures/pulsehash_v1_1_k32_witness.json
```

### Remaining gates

The default v3 KHeavyHash adapter rejects the four dedicated D=8 study
identities even without the study feature. Historical controls still pass.
The journal remains isolated from accepted state. Live writer integration,
arbitrary reorganization, CPU/GPU migration, public parameter measurements
and launch approval remain separate gates under #1410, #1466, #1628 and #781.

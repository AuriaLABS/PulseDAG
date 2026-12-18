# PulseHash replay after a RocksDB restart

This study takes the four [mixed DAG fixtures](POW_PULSEHASH_MIXED_REPLAY.md) from
[#1711](https://github.com/AuriaLABS/PulseDAG/pull/1711) through a temporary
RocksDB database. Each profile has 32 post-genesis blocks. The matrix and
SHAKE256-24 study algorithms each use distinct identities for integer and
64-bit fractional work. Each profile also runs a competing-spend history.

The first eight histories use D=2. Slots 8 and 9 in the zero-based exchange
add the [D=8 matrix Q64 pair](fixtures/pulsehash_v1_1_mixed_d8.json).
These share a chain identity, so the negative controls use the D=2 matrix
Q64 histories at indices 1 and 5 respectively. The retarget divisor comes
from the local fixture selection throughout replay and branch changes.

For D=8 the runner enables `pulsehash-study` in core and storage. For each slot from 17
through 32 it rebuilds selected parents using only earlier recovered headers,
calls the same difficulty adapter as the offline RPC and checks the stored
submission against a fresh CPU job. Missing tip selection must fail. This
tests a linear suffix after a mixed DAG in an isolated database. It does
not supply the live node with a trusted tip or a production storage format.

## Signed D=8 storage frames

The first eight histories keep their raw envelope records. For indices 8 and
9 the child writer checks that the raw envelope fails frame decoding, then
validates and encodes each suffix block as a `pulsehash-hybrid-envelope-v1`
record. The index comes from the test driver. The checked-in D=8 fixture
supplies the chain ID, genesis and expected target for each slot independently
of the stored data. Both encoding and decoding enforce the hybrid body budget,
witness commitments, PulseHash proof and spend authorizations. The exchange
retains its tighter 16 KiB record limit within the 2 MiB frame limit.

After recovery, the reader verifies all 16 frames per D=8 history, follows the
parent hashes from the pinned checkpoint to the pinned tip and checks both
the transaction ID and witness ID at slots 17 and 32. It must reproduce the
original envelope bytes exactly before core repeats the consensus and spend
checks. A valid frame alone grants no UTXO or reward authority.

## Competing spends

Slots 5 and 6 independently spend the same synthetic opening output. Slot 7
spends the output of 6. Each branch must verify against its own prestate,
including both signature components and its own state root. At merge 9 the
fixture follows parent 5. The independently pinned GD-08 order must produce
the same view, skipping 6 and 7 with zero fee credit. The signed prefix of
16 retains 99 units. Slots 17 and 32 spend only the winning lineage, leaving
97 units. All conflicts occur before the checkpoint. This fixed topology
does not define a general merge policy or settle rewards.

Regenerate the additional pins with OpenSSL 3.5 using
`python3 scripts/pulsehash_mixed_study.py --emit-conflicts`.

## Independent accounting after recovery

After Rust has verified the recovered bytes and signatures, the runner feeds
the ordinary spends from the recovered checkpoint and suffix to the
[GD-08 accounting oracle](../scripts/native_v3_gd08_utxo_accounting_oracle.py).
The test-only Rust bridge also runs the hybrid GD-08 accounting code from
[#1765](https://github.com/AuriaLABS/PulseDAG/pull/1765) on those same bodies.
It reconstructs the bound genesis, verifies the hybrid commitments and derives
the GHOSTDAG graph using only the matrix Q64 D=8 verifier. It requires the
same result when the bodies arrive in reverse order. A missing tip, duplicate
block or modified spend must fail. The original provisional PoW fixture in
#1765 is separate and cannot be selected by this bridge.

The Python mixed study supplies the exact non-genesis roles and block IDs
used to reproduce the pinned order digests at slots 16 and 32. The accounting
check compares the accepted IDs, skipped IDs and reasons, fee per block,
balances, final outpoint and UTXO root for both hypotheses. The report must
match Rust on every field, including block roles, heights and the order
digest. Both architecture logs retain the four compact Rust reports under
`GD08_D8_REPORT`. The comparison must reject changes to the report's order,
digest, fee attribution or red exclusion reason.

| Recovered view | Accepted slots (regular / competing) | Fees | Balance |
| --- | --- | --- | --- |
| 16 | 10 / 5 | 1 | 99 |
| 32 | 10, 17, 32 / 5, 17, 32 | 3 | 97 |

In the competing history slot 6 loses its input. Slot 7 spends that losing
output. Its reason changes from an unavailable input under `all_envelopes`
to a red exclusion under `eligible_only`. Both yield the same root in this
fixture. The check cannot choose a red policy. It assumes one mature test
output and excludes all reward claims and issuance.

## First maturity from an empty genesis

A separate in-memory experiment fixes the verified five-sibling fork
at its join under trial K=3. It replays every selected child through
economic position 7,202. Each child has one parent. The D=8 window uses
only the selected ancestry. Each proof, claim, witness root and spendable
root is checked before advancing. There is no opening coin, supplied
score, finality signal, rollback or database restoration in this test.

Under the trial rule, spends see the parent state. Releases enter the
closing view after ordinary spends. The first claim earns its subsidy at
position 1. Its age first reaches 3,600 economic seconds at position
7,201. A valid spend at that same position fails. At 7,202 it pays one
atom in fees and the second claim matures. The fee goes back into the
reserve. The spendable balance plus the reserve equals issuance.

| Score | Height including red | Height excluding red | Issued atoms | Reserved atoms | Spendable atoms |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 7,200 | 7,196 | 7,197 | 2,637,337,660,648 | 2,637,337,660,648 | 0 |
| 7,201 | 7,197 | 7,198 | 2,637,703,957,546 | 2,637,337,660,649 | 366,296,897 |
| 7,202 | 7,198 | 7,199 | 2,638,070,254,443 | 2,637,337,660,650 | 732,593,793 |

Run `python3 scripts/pulsehash_d8_maturity.py` to re-mine both transcripts
from the pinned owner and transaction IDs. Regeneration with `--emit`
uses OpenSSL 3.5 and public test seeds. Rust regenerates and checks the
Ed25519 and ML-DSA-65 spend in
`cargo test --locked -p pulsedag-core --features pulsehash-study --lib pulsehash_d8_first_mature_hybrid_spend`.
Both implementations compare the SHA-256 digest of the concatenated raw
suffix block IDs and all six boundary reports. The height difference
depends on the red rule. Neither alternative is approved for deployment.

### Durable first spend in the selected-and-blue study

The feature-gated `PulseHashMaturityJournal` starts with a verified
`FirstMaturity` at 7,200. The journal stores the next two bodies, membership
keys and a complete closing view for each economic position in a separate
directory. Each synchronous batch includes all live UTXOs, the reserve,
supply, cumulative fees, root, tip and generation. A mutex serializes
comparison of the full prior boundary, audit, validation and publication.
An uncertain write leaves the writer unavailable until audited recovery.

The exchange uses the eligible-only example and a public test signature
generated with `python3 scripts/pulsehash_d8_maturity.py --emit-spend`.
A fresh temporary directory is required. From the repository root run

```sh
scratch=$(mktemp -d)
export PULSEDAG_MATURITY_EXCHANGE="$scratch/mature.json"
python3 scripts/pulsehash_d8_maturity.py --exchange "$PULSEDAG_MATURITY_EXCHANGE"
cargo test --locked -p pulsedag-storage --features pulsehash-study --lib \
  first_mature_spend_survives_atomic_reopen -- --ignored
```

Recovery replays the opening from genesis and requires an independent
suffix. It compares all keys, including prior journal entries. The database
cannot serve as a checkpoint by itself. This experiment covers a duplicate
signed submission, a bad fee, a stale base, an incomplete expected suffix
and a missing journal key. It has no production identity, general fork
rollback, live route or authority over accepted storage.

## Pending rewards before the first maturity

The `pulsehash-study` entry `inspect_pulsehash_d8_from_genesis` takes the
locally pinned binding and genesis time, the tip, complete bodies and an
explicit hypothesis. It reconstructs the frozen genesis and accepts no
opening UTXOs. Up to 32 blocks at 500 ms cannot mature any reward. Every
branch must therefore commit the empty spendable root. A five-sibling
test at trial K=3 checks a join with one red, a re-mined branch with a
false root, a foreign genesis time and a signed spend of a fictitious coin.

Only the test exchange uses the fixture's synthetic opening of 100 atoms.
It runs the same reward calculation on each recovered ordinary report.
The two hypotheses couple ordinary eligibility and monetary time for this
comparison. Under `eligible_only`, each red claim still has to validate but
receives no score, subsidy, fees, maturity time or settlement outpoint.
All eligible reserves remain pending. A fee moves value from a spendable
output to a reserve without increasing issuance.

| View | Hypothesis | Score | Issued atoms | Reserved atoms | Spendable fixture atoms |
| --- | --- | ---: | ---: | ---: | ---: |
| 16 | All | 16 | 5,860,750,356 | 5,860,750,357 | 99 |
| 16 | Selected and blue | 14 | 5,128,156,562 | 5,128,156,563 | 99 |
| 32 | All | 32 | 11,721,500,713 | 11,721,500,716 | 97 |
| 32 | Selected and blue | 30 | 10,988,906,919 | 10,988,906,922 | 97 |

The table gives the expected results for both histories. Python reconstructs
each amountless claim from its fixture slot and binding, derives its block-bound
outpoint and interpolates the first six-hour emission quantum in integers.
The comparison covers 192 positions across two histories, two views and two
hypotheses. Each log retains the positions under `GD08_D8_CLAIM`.
Run `python3 scripts/test_pulsehash_rocksdb.py` for the exchange and
`cargo test --locked -p pulsedag-core --features pulsehash-study --lib pulsehash_d8_pre_maturity`
for zero-genesis replay.

These projections cannot select the red policy, validate finality, spend a
mature reward or authorize a write to accepted storage. No live RPC, mining
or launch gate changes.

## Restart and replay

1. The core test exports the exact hybrid-signed 16-envelope snapshot and the
   16 following envelopes. Independent pins in the repository supply the
   expected identity, checkpoint, signer, order and state.
2. The storage test commits the identity seal, generation 16, exact snapshot
   bytes and both signature components in one synchronous write batch. It
   closes RocksDB and opens the directory read-only to recover the records.
3. The test reopens the writer, checks the recovered checkpoint and adds the
   reverse-delivered suffix in a second synchronous batch with generation 32.
   After writer exit, recovery and read-only open, it reads all 16 committed suffix
   records and compares the checkpoint with the first read.
4. The core test reconstructs the claim from the persisted signature and
   independently pinned payload. The hybrid checkpoint reader verifies both
   signatures and the saved byte stream. The v3 replay then verifies the graph,
   PoW, retarget, GD-08 order, witness roots, spend signatures and UTXO state from
   those recovered blocks. It compares all GHOSTDAG metadata, order digest and
   final UTXO fields with uninterrupted replay and verifies the pinned final
   root. The test applies three synthetic spends, leaving 97 of 100 units.

The on-disk seal holds the fixture schema, effective chain ID, genesis and
configuration digest. It is compared with the identity supplied by the core
test before reading the other records. The test persists the raw signatures.
It reconstructs the signer's public keys and expected payload from the same
deterministic test inputs used in the in-memory study. Batch generation is a
count of post-genesis fixture envelopes and differs from block height and blue
score.

| Control | Expected rejection |
| --- | --- |
| Open with another work profile's seal | Foreign database identity |
| Request generation 32 from the generation-16 store | Suffix is uncommitted |
| Delete one committed block while retaining generation 32 | Incomplete suffix |
| Modify the persisted snapshot | Signed digest mismatch |
| Modify the persisted ML-DSA component | Hybrid signature verification |
| Substitute a block from another work profile | Envelope identity check |

All changes are exercised in disposable unit-test code. The checked-in payloads
still require the complete signed prefix and its external opening view. The
storage test uses its own keys and frame layout in a separate database
directory. For each profile two child writers exit without dropping the DB.
The first exits with the suffix batch prepared but unsubmitted (86). The
parent reopens for recovery and requires generation 16, an unchanged signed
checkpoint and all 16 suffix keys absent. A fresh writer retries and exits
after synchronous write acknowledgement (87). Recovery must return generation
32 and every original byte before core replay. Any other exit status fails.
This covers process exit at fixed boundaries. Mid-write interruption, power
loss, accepted-disk format migration, pruning, peer recovery and
authoritative monetary replay are further integration work.

## Reproduction

From the repository root with Rust and the dependencies for the existing
`pulsedag-storage` crate installed:

```sh
python3 scripts/test_pulsehash_rocksdb.py
```

The runner invokes the core and storage test binaries in sequence, checks that
all ten histories ran at each step and removes the temporary databases when
it exits. The candidate workflow runs the exchange on Linux x86-64 and ARM64.
The runner requires one recovery marker for each D=8 history.

## Late competing branch after restart

For each of the five non-conflict histories, the restored core test constructs
two additional signed blocks descending from slot 9. They arrive after
checkpoint verification. The child alone must fail ancestry checks and
the pair must validate against the retained slot 9 state. Applying the pair
directly to the live checkpoint must fail. Altering either ML-DSA witness
must also fail against the historical state.

A newly mined variant of slot 17 merges the pair. Both side blocks are red
in this fixed graph. GD-08 replay must spend only at 10 and 17, retaining
98 units and charging two fees. The state root must match the original
slot 17. The side blocks are generated in memory after disk recovery.
This does not exercise peer delivery, pruning or a change of selected tip.

## Selected parent changes after recovery

For each original profile a second, independent fork extends the competing
pair to eight blocks after slot 9. A new merge selects this branch over the
seven-block branch ending at the recovered checkpoint. The test requires
strictly greater blue work and identical metadata for reversed header input.
The selected-chain delta only describes the spine. Full GD-08 replay from
the opening view must include the two competing spends (101 and 102),
exclude spend 10 and remove its output. Both scenarios retain 98 units and
charge two fees, so the test also compares exact state roots and outpoints.

This is an in-memory replay over retained bodies following RocksDB recovery.
It exercises neither a live database rollback nor a finality policy allowing
replacement of a trusted checkpoint.

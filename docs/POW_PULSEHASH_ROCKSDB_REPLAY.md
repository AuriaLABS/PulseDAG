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
directory. The disposable v2 store requires a fresh replay. It cannot
open or upgrade a v1 journal. Each synchronous batch includes all live
UTXOs, the reserve, supply, cumulative fees, root, tip, generation, chain,
genesis, eligibility rule, header history digest and GD-08 order digest.
A mutex serializes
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

The same test opens a second store for four child-process exits. For each
of the release at 7,201 and the signed spend at 7,202, the child stops
after validation just before persistence (86), then a fresh child retries
and stops after synchronous write success but before publication (87).
The parent replays from genesis on every open. It must reject the opposite
suffix, match every expected key, verify the pinned tip and root, and
reject a stale retry after the acknowledged write. The hooks exist only
in the storage unit-test binary. An exit at these two boundaries leaves
mid-write failure, power loss and device durability untested.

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

## Competing children at the first spend

The first-maturity storage test above also reopens the release at 7,201
and its first child at 7,202. One explicit `replace_terminal` call can
replace that child with a preferred sibling. The writer retains the
verified parent and evaluates the new body from that parent. Both children
must have the same parent, expected target, height and blue score. Their
Q64 work is equal, so the smaller verified block ID wins the study tie.
Regular submissions cannot request this switch.

| Winning body at 7,202 | Spendable atoms | Reserved atoms | Fee included in reserve |
| --- | ---: | ---: | ---: |
| Claim and signed spend | 732,593,793 | 2,637,337,660,650 | 1 |
| Claim only | 732,593,794 | 2,637,337,660,649 | 0 |

Both outcomes conserve 2,638,070,254,443 atoms. Each switch advances the
local generation from 3 to 4 at the same economic position. One synchronous
batch removes the displaced body and membership, records the displaced ID
and replaces the head, UTXOs and journal entry. Reopening requires a fresh
replay through 7,200 followed by the release, displaced child and winner in
commit order. Supplying only the final chain or a different displaced ID
fails the audit.

The [sibling vectors](fixtures/pulsehash_v1_1_maturity_siblings_d8.json)
are checked during `--exchange`. Regenerate them with
`python3 scripts/pulsehash_d8_maturity.py --emit-siblings`. The two
claim-only IDs straddle the signed ID. A third child wins the ID comparison
and has valid work but commits the wrong UTXO root. The test checks both
directions of the switch, competing retries and an extra membership key.
This bounded study cannot select among arbitrary branches, establish
finality, roll back a checkpoint or write production state.

## Replacing the release and the spend

The offline `replace_pair` test starts from a common verified opening at
7,200. Each branch has its own release at 7,201 and child at 7,202. The
writer verifies each body, derives the target from its own selected
history and compares the sum of the two Q64 work values. The shared prefix
cancels. Equal work uses the smaller tip ID. Both stronger tips in this
fixture have **larger** IDs than the weaker tips.

| Release interval | Child bits | Q64 work for both blocks |
| --- | --- | ---: |
| 500 ms | `0x207fffff` | 73,786,985,090,932,277,248 |
| 50 ms | `0x207e5c90` | 74,265,348,547,247,645,134 |

Both outcomes match the balances in the table above. One batch replaces
both journal entries, removes the two old bodies and memberships, records
both displaced IDs and publishes generation 4. Recovery requires the old
release and child followed by the new release and child. An exit before
the batch leaves generation 3. An exit after sync leaves generation 4.
Two concurrent callers using the same base receive one success and one
stale result. A second switch, an incorrect child target, a bad state root
or an incomplete audit trail must fail.

Use the fresh exchange from the first-spend example above. The existing
cross-architecture job runs this case with the K=3 fixture. The generator
also recognizes the separate K=32 transcript from #1792 when used with
its matching replay implementation.

```sh
export PULSEDAG_PAIR_SOURCE="$PULSEDAG_MATURITY_EXCHANGE"
export PULSEDAG_PAIR_CASES="$scratch/pairs.json"
python3 -O scripts/pulsehash_d8_pair.py "$PULSEDAG_PAIR_SOURCE" "$PULSEDAG_PAIR_CASES"
cargo test --locked -p pulsedag-storage --features pulsehash-study --lib \
  pulsehash_history_disk::maturity::tests::two_position_replacement -- --ignored --exact
```

The writer retains just two rollback points and consumes both on either
kind of switch. This study has no live admission route, arbitrary-depth
reorganization, production writer or public network activation.

## Competing solutions from the same generation

The [independent vector](fixtures/pulsehash_v1_1_atomic_d8.json) starts at
zero issuance. Five siblings and their join form generation 1. In this
test only, the selected-and-blue hypothesis counts five positions. The
first two valid nonces for its successor are 1 and 9. Two CPU lanes find
those same block IDs through the in-process HTTP template and share check.

The daemon integration test consumes the same vector in a separate process.
It revalidates the complete bodies and both solutions against one pinned
RPC job. A substituted durable history must prevent either write. After
restoring the fixture, two threads compete under one lock. A synchronous
batch persists the winning body, membership, journal, header history,
tip, generation, order digest, UTXO root, reserve rows and supply before
the in-memory view changes. The test reopens RocksDB, compares every key,
decodes the stored frames and checks full replay against Python's pins.
Both old shares must then fail and a new job must be possible.

A second test launches two child processes against fresh directories. Each
uses the same writer and the first valid solution. Exit 86 occurs with the
batch ready, before submission. The parent must recover generation 1 and
still accept the original work. Exit 87 occurs after synchronous acknowledgement
but before publication. The parent must recover generation 2 and reject the
old parent. Both exits skip Rust destructors. Recovery opens RocksDB with
write access for WAL replay and checks the whole keyspace and decoded frames.
This leaves interruption inside the write and physical power loss untested.

Run `python3 scripts/pulsehash_d8_atomic.py` to check the vector. The two
Rust commands are
`cargo test --locked -p pulsedag-rpc --features pulsehash-study --test pulsehash_d8_rpc_study`
and `cargo test --locked -p pulsedagd --features pulsehash-study --test pulsehash_atomic_d8`.
These tests share vectors. There is no live submission endpoint, mature
spend, production database writer or crash-durability claim.

## Two-process HTTP and durable receipt

Run `python3 scripts/test_pulsehash_d8_loopback.py` from the repository root.
This compiles two opt-in test binaries. The daemon test binds an ephemeral port
on 127.0.0.1. A separate miner test connects directly with redirects and
proxies disabled. Only this test process registers the one-generation route.
The regular node, public RPC, network configuration and mining flags stay
unchanged.

The server retains the sealed job and body. For this study the job ID is
SHA3-256 over the following sequence.

1. ASCII `PulseDAG/PulseHash-D8/nonce-job-study/v1` and one zero byte.
2. The generation as eight little-endian bytes.
3. The 32 raw bytes of the verified history commitment.
4. The 64 lowercase ASCII hex bytes of the chain-bound block ID after
   setting the template nonce to zero.

Python recomputes the ID from the pinned base. The miner checks that ID and
every template field. A submission carries only `job_id` and `nonce`. The ID
identifies work and confers no authority. The server verifies the proof on
the retained template before matching one of the two allowed fixture bodies.
The writer rechecks the job and complete base under the same lock as the
synchronous batch.

The client tests a wrong ID, an injected header and an invalid nonce before
racing two valid CPU solutions. Exactly one request must return HTTP 201 and
its block ID. The competitor and both retries must return 409. The template
then returns 410. After shutdown the daemon reopens the database, checks all
rows and replays the frames. The harness requires the HTTP receipt and the
recovered tip to match the same independently pinned successor.

This first pair checks a bounded, claim-only D=8 fixture before maturity.

### First signed spend across two loopback sessions

For each K=3 and K=32 example the runner starts two new daemon and CPU
worker pairs in sequence.
The first daemon replays the eligible-only example to 7,200 and creates a
private journal. Its successor must recover the release at 7,201 from that
directory and a separate genesis replay. Only then can it offer the signed
spend at 7,202. A local issuer supplies a timestamp and transactions.
The journal derives the parent, height, blue score and target from its
audited view. The core derives the witness and spendable state roots,
checking spends before releasing newly mature coins. The journal then
preflights the nonce-zero body on a disposable copy, including the target,
hybrid witness, spend, supply and state root. It retains the full draft.
The worker receives only the chain, job ID and nonce-zero header.

The job ID is lowercase SHA3-256 over these concatenated fields in order.
Integers use unsigned 64-bit little-endian encoding and digests use 64
lowercase ASCII hex digits.

1. The ASCII domain `PulseDAG/PulseHash-D8/maturity-job/v2` and one zero byte.
2. The publication generation, starting at one for the opening.
3. The RPC history digest over chain, genesis, generation, tip and sorted
   non-genesis header IDs, including reds.
4. The authenticated GD-08 order digest, including genesis, anchor indices
   and roles for the entire verified fork and selected continuation.
5. The prior UTXO root and canonical nonce-zero block ID.
6. Prior economic score, spendable atoms, reserve, issuance and cumulative fees.

Under the writer lock the journal audits the database, recomputes the job
ID and rebuilds the proposed block from the retained draft and submitted
nonce. It checks the actual D=8 proof and monetary transition before a
synchronous write. The expected tip is checked by the harness after
acceptance. Python reconstructs the job ID and compares both history and
order before work and after reopening. This bounded replay keeps all IDs
in memory and rehashes them at publication and work boundaries.

The two-session worker compares the entire header and job ID with the
local Python reference before mining. Its CPU profile comes from the
selected fixture. Workers search from zero. The first valid nonces are 5 and 2 for K=3 and
zero at both positions for K=32.
Injected transactions and invalid work must fail. Concurrent identical
submissions must yield one 201 and one 409, and a retry must return 409.
The second daemon must also reject the first worker's original submission.
Each reopened tip must equal the HTTP receipt and the Python block ID.
The K=32 storage test also races two distinct valid nonces for one signed
draft. Only the winner may leave a body or membership key. Recovery must
reject an altered order even if the head and journal agree on the forgery.

### Two jobs from one issuer without a restart

The same runner tests a single server and CPU worker per profile. The server
receives the verified prefix through 7,200 and two local proposals. Neither
proposal includes a header, expected tip, target or job ID. Two 50 ms gaps
ending at 7,200 and 7,201 take the signed child's target out of the D=8
deadband. The child itself follows the release by 500 ms.

The continuous worker receives its own copy of the opening, its history
and order commitments, and the two local timestamp/body pairs before the
daemon starts. The fixture fixes the chain and genesis. The worker replays
the opening from genesis and checks the resulting commitments against
Python. Before each search it derives a draft and job ID locally. Only an
exact match on chain, full header and ID yields a CPU job. The matrix and
target come from the verified view. A matching receipt lets the worker
append the solved block and derive the next job from its actual parent.

Each generation exercises seven rejected offers. They change the chain,
generation, parent, target, state root or starting nonce, or supply a
different valid timestamp with its own matching job ID. The runner checks
both local IDs and targets against Python for each profile. This checks
consistency across processes under a trusted local test runner. The worker
replays full bodies in memory. Authenticating a remote issuer and supplying
trusted inputs to a production miner remain open.

| Profile | Release search | Release nonce at `207fffff` | Spend nonce at `207e5c90` |
| --- | --- | --- | --- |
| K=3 | Odd nonces | 5 | 0 |
| K=32 | Even nonces | 10 | 0 |

Both searches deliberately skip the fixture's release winner. The next
job must name the actual winner as its only parent. Two concurrent work
requests share a job. Each read audits the journal, including cache hits.
An invalid proof returns 422 and leaves the job available. Exactly one
duplicate submission earns a 201 after sync. A stale retry returns 409
even while the next job is active. The issuer returns 410 at the end of
the two positions. A failed storage audit stops issuance and maps to 503.

Python independently searches the same nonce ranges and checks both
headers, job IDs and receipts. After shutdown the daemon replays from
genesis and reopens the journal with the two actual blocks. The recovered
history, order and tip must match the independent replay. Run
`python3 scripts/test_pulsehash_d8_loopback.py` for both profiles.
This feature-gated study uses disposable storage and fixed local bodies.
It has no live mempool, production writer, public route or network identity.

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

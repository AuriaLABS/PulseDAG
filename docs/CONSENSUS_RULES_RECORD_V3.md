# Record of the native v3 consensus rules

Status: candidate of 1 January 2027. On that day the protocol owner approved that the identity
of the public testnet commits to this digest. No identity does so yet, and the approval does
not cover the values, several of which are provisional.
TESTNET NO-GO / MAINNET NO-GO / monetary mining OFF / contracts INACTIVE.

Two nodes that apply different rules split. If their network identity does not name the
rule, they also believe that they are on the same network. The
[record](fixtures/native_v3_consensus_rules.txt) names all rules that can have this effect,
so that an identity can commit to one digest:

`fde375bb2c6f4342fadaf4df94b80f58246bca96e361d250fc555faf7ab45df6`

## What was missing

| Rule | Identity of the study node | Offline vectors of #1049 | Record |
| --- | --- | --- | --- |
| Header version, proof, work, difficulty, K | yes | yes | yes |
| Direct parents, merge set | no | yes | yes |
| Merge depth | no | since the fourth | yes |
| Finality depth | no | **no** | yes |
| Monetary policy, cadence, maturity | no | yes | yes |
| Signature domain, inputs and outputs of a spend | no | yes | yes |
| Limits of a block body: transactions, bytes, signatures, outputs | no | **no** | yes |
| Formats of header, body root, transaction, address, claim, reward outpoint and state tree | no | **only through the genesis, or a tag** | yes |

The body limits matter most. A block with 129 signatures is valid for a node that allows 256
and invalid for one that allows 128, and no identity told them apart.

The finality point of a node depends on what it saw, but the depth is still a rule for all.
From the same blocks in the same order, a node with depth 20 takes a branch that a node with
depth 19 refuses. Its point never goes back, so the two stay apart. Equal depths do not
exclude a split after a long partition; see [the depth limits](GD08_DEPTH_LIMITS.md).

## Format

ASCII lines `name=value` under a title, each with a line feed, in a fixed order. Numbers are
decimal without leading zeros. The digest is the SHA-256 of these bytes. There is exactly one
encoding of one set of rules, and the Python parser refuses any other.

`crates/pulsedag-core/src/consensus_rules_v3.rs` writes the record from the constants that
the code applies. That includes the numbers of the retarget, which the referenced document
also states: a document alone does not notice a changed constant. Its test compares it with
the file, so a changed constant fails CI until the record is changed on purpose. Rules
without a constant have a name with a revision, such as
`gd08_2_repetition=unsettled-may-repeat-v2`. **No test notices if such behavior changes and
its revision does not**; that remains a matter of review.

`scripts/tests/test_native_v3_consensus_rules.py` checks the file without that Rust code: it
computes the digests of the referenced documents, the monetary commitments and the maturity,
takes the formats from the independent oracles, and checks that the limits fit together.

## What is left out on purpose

- **Largest timestamp ahead of the clock.** It depends on the clock of a node, and a block
  that is refused today is valid later. The offline vectors name it with 1 s and the study
  node uses 2 s. One value is still to be chosen.
- **GD-08 rule 6.** It says how a node recovers, which no other node can see.
- **Chain ID, labels, genesis and its timestamp.** They are the identity, which commits to
  this digest.
- Limits of the pool, the network and mining templates.

## Before an identity uses it

1. Fix the provisional values after the delays between real machines are measured: K, direct
   parents, merge set, merge depth and the body limits.
2. Remove `candidate` from the title, and derive chain ID and genesis from the final digest.

# GD-08 checkpoints (study)

**Status: in memory only. No node writes or reads a checkpoint yet.** NO-GO unchanged.

A GD-08 node opens by replaying every block since genesis and keeps every body in memory.
With the finality point of [`GD08_DEPTH_LIMITS.md`](GD08_DEPTH_LIMITS.md) a history can
start there instead. No consensus rule changes.

## What a checkpoint holds

- The monetary state at the finality point P: spendable outputs, pending rewards, totals
  and the provenance that authorizes spends.
- The blocks beside P that a later block may still merge, with their derived values.
- Below P: the last K+2 selected ancestors, their blues and all descendants of these below
  P, for the anticone limits of GD-05; and 20 selected ancestors for the difficulty.

The blocks above P are not in it. Whoever resumes accepts them again with every check.

`Gd08ChainV3::checkpoint` makes one, `resume` starts from it, and `forget_below_finality`
drops the same history in a running node. Equal accepted blocks give equal bytes and the
same digest, also in a node that has already forgotten.

## What protects it

The header of P commits to the spendable outputs only. Nothing in the chain commits to the
pending rewards, the provenance or the derived values of old blocks. A change that swaps the owner
of a pending reward passes every local check and shows only when that reward matures.
The digest covers everything, so it is what has to be authenticated.

## Evidence

- Random graphs with hostile parents: a full index, a cut one and a resumed one give the
  same answers to 240 proposals each. Extra local run: 15,003 graphs.
- Random histories with repeated, conflicting and late spends: the same blocks, receipts,
  roots and digests in a full, a forgetting and a restarting node. Extra local run: 401.
- Leaving out the blues of P, all but one ancestor, or part of the difficulty window makes
  these tests fail.

Release build, one selected chain, easy proofs and few spends:

| Blocks | Make | Size as JSON | Resume, with 28,800 blocks checked again |
| ---: | ---: | ---: | ---: |
| 40,000 | 0.7 s | 6 MB | 0.9 s |
| 70,000 | 1.6 s | 23 MB | 1.9 s |
| 100,000 | 1.2 s | 40 MB | 1.5 s |

The ledger goes back to P and returns, so the node accepts nothing while it makes one.

## Open

1. **Provenance grows for ever.** It names every output and transaction there ever was,
   because a block that spends a long-gone output is valid today and the spend is skipped.
   To forget them, the rule must say when such a block becomes invalid. All nodes must
   agree, so this is a consensus decision.
2. **Who vouches for the digest**: the node itself when it reopens its own history, and a
   signer for a new node.
3. Writing it to the journal, deleting old bodies, and serving peers that ask for them.

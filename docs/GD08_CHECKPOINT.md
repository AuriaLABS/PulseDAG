# GD-08 checkpoints (study)

**Status: the study node writes one for itself and reopens from it.** NO-GO unchanged.

Without a checkpoint a GD-08 node opens by replaying every block since genesis and keeps
every body in memory. With the finality point of [`GD08_DEPTH_LIMITS.md`](GD08_DEPTH_LIMITS.md) a history can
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

## In a node

The owner decided on 31 December 2026 that a node may rely on a checkpoint that it wrote
itself if the digests agree. A new node still needs a signed one, or replays everything.

- `Gd08JournalV3::checkpoint` writes it with the head in one synced batch and drops the
  same history from memory. The head commits to the manifest, and the manifest to the
  checkpoint. A write that fails closes the writer, as for blocks.
- The study node looks once a minute and makes one after every 28,800 accepted blocks, if
  the finality point has moved. It accepts nothing meanwhile.
- `open` starts from the checkpoint and checks the blocks above its point again. A
  damaged checkpoint is refused; nothing falls back or repairs by itself.
- **No body is deleted.** Peers still get the whole history. A body below the point is
  checked when it is read, not when the node opens.
- `pulsedagd --gd08-verify LOCAL_PIN_JSON SIGNED_PROFILE_JSON HISTORY_DIR` trusts nothing
  stored. It replays every block, makes the checkpoint again on the way and compares it.
- The digests detect damage. Whoever can write to the directory can also write digests
  that agree, and then only the full replay tells.

## Evidence

- Random graphs with hostile parents: a full index, a cut one and a resumed one give the
  same answers to 240 proposals each. Extra local run: 15,003 graphs.
- Random histories with repeated, conflicting and late spends: the same blocks, receipts,
  roots and digests in a full, a forgetting and a restarting node. Extra local run: 401.
- Leaving out the blues of P, all but one ancestor, or part of the difficulty window makes
  these tests fail.

- Three study nodes with M = 100 and F = 400, random kills, pauses and cuts, one of them
  longer than F: same tip and totals at the end. All three histories passed `--gd08-verify`,
  and a new node took the whole history from the two others. The node that was cut off kept
  one side block that the others refuse, as before.

In memory. Release build, one selected chain, easy proofs and few spends:

| Blocks | Make | Size as JSON | Resume, with 28,800 blocks checked again |
| ---: | ---: | ---: | ---: |
| 40,000 | 0.7 s | 6 MB | 0.9 s |
| 70,000 | 1.6 s | 23 MB | 1.9 s |
| 100,000 | 1.2 s | 40 MB | 1.5 s |

In the journal, without spends:

| Blocks | Node stops for | Open from checkpoint | Full replay |
| ---: | ---: | ---: | ---: |
| 30,000 | 1.7 s | 1.1 s | 2.3 s |
| 60,000 | 2.5 s | 1.5 s | 5.5 s |
| 90,000 | 3.0 s | 2.0 s | 6.8 s |

Both grow with the provenance, which is written in full each time.

## Open

1. **Provenance grows for ever.** It names every output and transaction there ever was,
   because a block that spends a long-gone output is valid today and the spend is skipped.
   On 31 December 2026 the owner declined a rule that would make such a block invalid after
   28,800 positions. Provenance is therefore kept in full, in memory and in each checkpoint.
   It could move to an index on disk without a change of rules.
2. A signer for the checkpoint of a new node, and a way to serve it.
3. Deleting old bodies. Somebody must still serve them to new nodes.

# How far back a new GD-08 block may reach

Status: approved by the owner on 30 December 2026 for the GD-08 study only. The values for a
public network are a separate decision. Monetary mining stays off.

Code: `crates/pulsedag-core/src/ghostdag_index_v3/depth.rs`.

## Problem

A new block may name any accepted block as its parent, however old. Two costs then grow
with the age of the chain:

1. **Cheap old blocks.** The difficulty of a block follows from its own past, so a child of
   the genesis block of the study needs about two hashes at any time. A node evaluates it in
   its own view: it takes the ledger down to the old parent and later back to the tip.
2. **Branches that can never be merged.** A block may merge 256 others. After a partition
   the losing branch is often longer. Its last block stays a tip for ever, and each mining
   template walks from the selected tip to the fork to find out again that it does not fit.
   This needs no attacker.

Measured in a release build on one core of an Intel Xeon at 2.30 GHz, with easy proofs, no
spends and the changes of all blocks retained (single runs):

| Chain length | At eight blocks per second | Old block, down and back | Each template with one stuck tip |
| ---: | --- | ---: | ---: |
| 1,000 | 2 minutes | 3 ms | 0.03 ms |
| 28,800 | 1 hour | 0.41 s | 12 ms |
| 86,400 | 3 hours | 1.9 s | 99 ms |
| 345,600 | 12 hours | 12.8 s | 872 ms |

A block has 125 ms. A move beyond the retained changes replays
the history from genesis instead, with every signature.

## Rules

**Merge depth M = 4,800.** No direct parent has a blue score more than M below the score of the
selected parent. This depends on the block alone, so all nodes agree. It is a consensus
rule. A miner drops such tips without a walk.

**Finality depth F = 28,800.** The finality point is the last block of the node's own
selected chain that lies F below its tip in blue score. It never goes back. The selected
chain of a new block must go through it. This depends on what the node saw. It is what
makes old blocks as expensive as current ones, and pruning will need it too.

With both rules an old block is refused in 5 microseconds, and a template with a stuck tip
takes 0.01 ms, both at 345,600 blocks.

## What it costs

- **Long partitions do not heal alone.** If two groups mine apart until each has F of its
  own, each keeps its chain for good. An operator has to choose one and delete the history
  of the other nodes.
- **New nodes have no finality point yet.** After a finality conflict they follow the
  first history that they get for long enough. Comparing the work of several peers before
  that is not written yet.
- **Blocks of a branch beyond M are never merged**, nor are their rewards paid. That is
  already so beyond 256 blocks.
- A majority attacker who mines in secret for longer than F cannot revert the nodes that
  are online, but can split new nodes from them. A larger F makes this harder.

## Options considered for F

| F | Partition that still heals | Worst move for one block | Assessment |
| --- | --- | ---: | --- |
| No limit | Any | Grows for ever | Not viable |
| 28,800 (1 hour) | 1 hour | 0.4 s | **Chosen for the study** |
| 86,400 (3 hours) | 3 hours | 1.9 s | Possible |
| 345,600 (12 hours) | 12 hours | 12.8 s | Safer against splits; needs a work budget for side blocks first |

Kaspa is described as final after 12 hours
(<https://igra-labs.gitbook.io/igralabs-docs/for-developers/igra-finality-explained>). It
does not evaluate the state of side blocks, so a deep fork costs it less. That is another
way to remove the first cost, but it changes what an accepted block means here, and it
does not stop anybody from filling disks with cheap old blocks.

For M, 4,800 (10 minutes) lets a group with 5% of the hash rate return after 10 minutes with
about 240 blocks, which is near the limit of 256 that exists anyway.

## How a node applies them

- It retains the changes of the last F accepted blocks, about 180 MB with bodies and index.
- A block refused by the merge depth is invalid, and so is the peer that sent it.
- A block refused by finality is left out, with its descendants, and the peer is not
  blamed. The node prints once per connection that the peer has *diverged*. If the tips
  stay different, the operator chooses one history, stops the nodes that hold the other
  one, deletes their history directory and starts them again.
- A node that has peers configured gives out no work while none of them is connected. It
  still accepts solutions of the work it gave out. An isolated miner therefore does not
  build a history that the others would refuse.

## Trials

Debug builds with M = 100 and F = 400, so that a few minutes go beyond both:

- Four nodes split in two halves. After 40 seconds they joined again by themselves. After
  three minutes they did not, and all four reported it. Once the histories of one half were
  deleted, all four had the same tip.
- Three nodes with random kills, pauses and cuts, one of them longer than F. The isolated
  node stopped giving out work and took the history of the others when it came back. All
  three ended with the same tip and totals, also after a restart. It kept one side block,
  solved from open work after the cut, that the others refused.

With the approved values, a release build joins two branches of 28,000 blocks in 1.3 s
(easy proofs, no spends).

## Not covered

- Pruning and signed checkpoints.
- Side blocks inside F with full proof of work. Each can still cost a move of up to F.
- Slower machines, and blocks with spends.

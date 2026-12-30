# Proposal: how far back a new GD-08 block may reach

Status: PROPOSAL. No rule changes with this document. The prototype
(`crates/pulsedag-core/src/ghostdag_index_v3/depth.rs`) is off outside its tests.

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

A block has 125 ms. With the 8,192 changes that a node retains today, deeper moves replay
the history from genesis instead, with every signature.

## Proposed rules

**Merge depth M.** No direct parent has a blue score more than M below the score of the
selected parent. This depends on the block alone, so all nodes agree. It is a consensus
rule. A miner drops such tips without a walk.

**Finality depth F, larger than M.** The finality point is the last block of the node's own
selected chain that lies F below its tip in blue score. It never goes back. The selected
chain of a new block must go through it. This depends on what the node saw. It is what
makes old blocks as expensive as current ones, and pruning will need it too.

With M = 4,800 and F = 28,800 the prototype refuses the old block in 5 microseconds, and a
template with a stuck tip takes 0.01 ms, both at 345,600 blocks.

## What it costs

- **Long partitions do not heal alone.** If two groups mine apart until each has F of its
  own, each keeps its chain for good. An operator has to choose one and delete the history
  of the other nodes.
- **New nodes have no finality point yet.** They follow the first history they get, so
  they must compare the work of several peers before they commit to one.
- **Blocks of a branch beyond M are never merged**, nor are their rewards paid. That is
  already so beyond 256 blocks.
- A majority attacker who mines in secret for longer than F cannot revert the nodes that
  are online, but can split new nodes from them. A larger F makes this harder.

## Options for F

| F | Partition that still heals | Worst move for one block | Assessment |
| --- | --- | ---: | --- |
| No limit | Any | Grows for ever | Not viable |
| 28,800 (1 hour) | 1 hour | 0.4 s | **Recommended for the study** |
| 86,400 (3 hours) | 3 hours | 1.9 s | Possible |
| 345,600 (12 hours) | 12 hours | 12.8 s | Safer against splits; needs a work budget for side blocks first |

Kaspa is described as final after 12 hours
(<https://igra-labs.gitbook.io/igralabs-docs/for-developers/igra-finality-explained>). It
does not evaluate the state of side blocks, so a deep fork costs it less. That is another
way to remove the first cost, but it changes what an accepted block means here, and it
does not stop anybody from filling disks with cheap old blocks.

For M, 4,800 (10 minutes) lets a group with 5% of the hash rate return after 10 minutes with
about 240 blocks, which is near the limit of 256 that exists anyway.

## If approved

1. Turn both rules on for the GD-08 study with M = 4,800 and F = 28,800.
2. Retain the changes of at least F blocks, about 180 MB with bodies and index.
3. Teach the block exchange that a block refused for its depth is not misconduct by the
   peer, and that its descendants are not missing parents.
4. Report a finality conflict to the operator, and offer no work while a node that has
   peers configured is connected to none.

The values for a public network are a separate decision, after measurements on it.

## Not covered

- Pruning and signed checkpoints.
- Side blocks inside F with full proof of work. Each can still cost a move of up to F.
- Slower machines, and blocks with spends.

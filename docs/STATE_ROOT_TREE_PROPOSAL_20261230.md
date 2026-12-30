# Proposal: a state root with a bounded cost per block

Status: PROPOSAL. Nothing in the protocol changes with this document. The prototype
(`crates/pulsedag-core/src/state_tree_v3.rs`) is not used by any other module.

## Problem

Each header commits to all spendable outputs in `state_root`. Today that is one SHA-256
over every output in ascending order, so each block hashes the whole set again. The cost
grows with the set, not with the block.

At eight blocks per second there are 125 ms per block, and about 691,000 blocks per day,
each of which adds at least one claim output. The measurements below pass 125 ms between
100,000 and 1,000,000 outputs; in a straight line that is near 330,000, or about half a
day of chain in which no claim is spent.

## Measurements

Release build, one core of an Intel Xeon at 2.30 GHz with SHA extensions. Only the root is
measured, not signatures, proof of work or storage. The flat root is one run; the tree
values are the median of 200 blocks.

| Outputs | Flat root, any block | Tree, block with one claim | Tree, 128 spends |
| ---: | ---: | ---: | ---: |
| 20,000 | 5.0 ms | 0.004 ms | 0.6 ms |
| 100,000 | 33 ms | 0.005 ms | 0.9 ms |
| 1,000,000 | 387 ms | 0.007 ms | 1.6 ms |

A spend is one input and two outputs here, so the last column has 384 changes. Building
the tree for 1,000,000 outputs takes 4.3 s, once, at start. It needs about 150 bytes of
memory per output, or 150 MB per 1,000,000 (calculated from the node size, not measured).

## Options

| Option | Cost per block | Proof for one output | Resists quantum computers | Assessment |
| --- | --- | --- | --- | --- |
| A. Keep the flat hash | All outputs | No | Yes | Stops working within the first day |
| B. Hash tree | Changes x tree depth | Yes | Yes, only needs SHA-256 | **Recommended** |
| C. MuHash | Changes | No | No, rests on discrete logarithms | Contradicts the hybrid signatures |
| D. LtHash | Changes | No | In doubt, see below | Too risky now |
| E. Flat hash every N blocks | All outputs, less often | No | Yes | Delays the problem and leaves blocks without a checked root |

- C: Kaspa uses MuHash for its UTXO commitment, so the approach works in a fast DAG. Its
  security does not survive a quantum computer, which is what ML-DSA-65 is there for.
- D: LtHash was published with a claim of at least 200 bits
  (<https://eprint.iacr.org/2019/227>). A preprint of September 2026
  (<https://eprint.iacr.org/2026/2083>) claims collisions for the common parameters with
  about 2^81 hash queries and at most 2^101 operations. We only read its abstract page and
  know of no peer review, but a new chain has no reason to take that risk.

## Recommended format

A binary radix tree. `H(tag, ...)` is SHA-256 over the length of the tag in one byte, the
tag and the fields. `text` is a `u64` length and the bytes. Integers are little-endian.

```text
key  = H("PulseDAG:state-tree:key:v1",  text(txid), index u32)
leaf = H("PulseDAG:state-tree:leaf:v1", key, text(txid), index u32, text(address),
         amount u64, coinbase u8, height u64)
node = H("PulseDAG:state-tree:node:v1", bit u16, side with 0, side with 1)
root = H("PulseDAG:state-tree:root:v1", count u64, top node if there is one)
```

`bit` is the first bit, from the most significant, in which the keys below differ. A node
always has two sides, so one set of outputs has exactly one tree, whatever the order of
the changes. An attacker who searches for keys with a long common prefix pays 2^n work for
n levels, and the depth cannot pass 256.

The tests compare 3,000 random changes with a separate direct definition, check that every
field changes the root, and pin four roots that an independent Python program also gives.

## What would change

- The meaning of `state_root` for GD-08 blocks. Its size (32 bytes) and the header stay.
- The GD-08 ledger keeps a tree next to its outputs and changes it with the same undo
  records. All GD-08 roots already go through one function, `live_root`.
- The root of the empty set, and with it the v3 genesis hash, the fixtures that pin it and
  the Python programs that compute roots.
- Study chains and journals made with the old root are no longer valid.

The old formats (v1 and v2 headers) keep the flat root.

It is cheapest now: the public testnet identity and genesis are not frozen. Afterwards it
is a hard fork.

## Not covered

- Proofs for one output and the download of a state from other nodes. The tree allows
  both; neither is written.
- A tree on disk. In this proposal it is in memory, as the outputs of GD-08 are today.
- The cost on slower machines and without SHA extensions.

## Decisions for the owner

1. Replace the flat root by option B for GD-08.
2. Do it before the testnet genesis is frozen.

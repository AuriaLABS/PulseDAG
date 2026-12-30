# State root of native v3 blocks

Status: approved by the owner on 30 December 2026 for native v3 (GD-08) blocks. Blocks with
v1 and v2 headers keep the flat root. Monetary mining stays off.

- Rust: `crates/pulsedag-core/src/state_tree_v3.rs`.
- Independent Python: `scripts/native_v3_state_tree.py`.

## Reason

Each header commits to all spendable outputs in `state_root`. It was one SHA-256 over
every output in ascending order, so each block hashed the whole set again. The cost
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

The whole acceptance of a block in the GD-08 chain, with easy proofs, few parents and no
spends, on the same machine (mean of 1,000 blocks):

| Spendable outputs at the end | Before | With the tree |
| ---: | ---: | ---: |
| 799 | 0.05 ms | 0.03 ms |
| 4,799 | 0.67 ms | 0.04 ms |
| 8,799 | 1.35 ms | 0.04 ms |

## Options considered

| Option | Cost per block | Proof for one output | Resists quantum computers | Assessment |
| --- | --- | --- | --- | --- |
| A. Keep the flat hash | All outputs | No | Yes | Stops working within the first day |
| B. Hash tree | Changes x tree depth | Yes | Yes, only needs SHA-256 | **Chosen** |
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

## Format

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

## Use

- The GD-08 ledger keeps a tree next to its outputs. After each position, and after each
  undo, it updates the outputs that changed.
- The ledger no longer adds up all outputs for each block. A complete replay and the start
  of a node still do, and rebuild the tree from nothing to compare (`audit`).
- The size of `state_root` (32 bytes) and the header are the same as before.
- The root of the empty set changed, and with it every native v3 genesis hash, the
  identities of the study chains and their fixtures. The Python programs derived all of
  them again. Study chains and journals from before are refused.

## Not covered

- Proofs for one output and the download of a state from other nodes. The tree allows
  both; neither is written.
- A tree on disk. It is in memory, as the outputs of GD-08 are today.
- The cost on slower machines and without SHA extensions.

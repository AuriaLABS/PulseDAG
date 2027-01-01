//! State root of native v3 blocks: a commitment to all spendable outputs whose cost per
//! block depends on what the block changes. See `docs/STATE_ROOT_TREE_V3.md`. Blocks with
//! v1 and v2 headers keep `UtxoState::compute_state_root`.
//!
//! The commitment is a binary radix tree over `SHA-256(outpoint)`. A leaf commits to its
//! key and to the whole output. An inner node commits to the first bit in which its two
//! sides differ and to both sides, zero first. Chains of nodes with one side do not
//! exist, so that the shape, and therefore the root, depends on the set of outputs and
//! on nothing else. A change only hashes the nodes above it again.

use std::sync::OnceLock;

use sha2::{Digest, Sha256};

use crate::types::{OutPoint, StateRoot, Utxo};

pub(crate) const KEY_DOMAIN: &[u8] = b"PulseDAG:state-tree:key:v1";
pub(crate) const LEAF_DOMAIN: &[u8] = b"PulseDAG:state-tree:leaf:v1";
pub(crate) const NODE_DOMAIN: &[u8] = b"PulseDAG:state-tree:node:v1";
pub(crate) const ROOT_DOMAIN: &[u8] = b"PulseDAG:state-tree:root:v1";

type Digest32 = [u8; 32];

#[derive(Debug, Clone)]
enum Node {
    Leaf {
        key: Digest32,
        hash: Digest32,
    },
    Inner {
        /// All keys below agree on the bits before this one.
        bit: u16,
        /// Empty after a change below, until somebody asks.
        hash: OnceLock<Digest32>,
        sides: Box<[Node; 2]>,
    },
}

#[derive(Clone, Default)]
pub struct StateTreeV3 {
    top: Option<Node>,
    outputs: u64,
}

fn tagged(domain: &[u8]) -> Sha256 {
    let mut hash = Sha256::new();
    hash.update([domain.len() as u8]);
    hash.update(domain);
    hash
}

fn text(hash: &mut Sha256, value: &str) {
    hash.update((value.len() as u64).to_le_bytes());
    hash.update(value);
}

fn key_of(outpoint: &OutPoint) -> Digest32 {
    let mut hash = tagged(KEY_DOMAIN);
    text(&mut hash, &outpoint.txid);
    hash.update(outpoint.index.to_le_bytes());
    hash.finalize().into()
}

fn leaf_of(key: &Digest32, output: &Utxo) -> Digest32 {
    let mut hash = tagged(LEAF_DOMAIN);
    hash.update(key);
    text(&mut hash, &output.outpoint.txid);
    hash.update(output.outpoint.index.to_le_bytes());
    text(&mut hash, &output.address);
    hash.update(output.amount.to_le_bytes());
    hash.update([u8::from(output.coinbase)]);
    hash.update(output.height.to_le_bytes());
    hash.finalize().into()
}

fn bit_of(key: &Digest32, bit: u16) -> usize {
    usize::from(key[usize::from(bit / 8)] >> (7 - bit % 8) & 1)
}

/// The first bit in which two keys differ.
fn split(a: &Digest32, b: &Digest32) -> Option<u16> {
    let byte = a.iter().zip(b).position(|(a, b)| a != b)?;
    let zeros = (a[byte] ^ b[byte]).leading_zeros();
    u16::try_from(byte * 8 + zeros as usize).ok()
}

/// Only what it commits to: which hashes are known already is not part of its value.
impl std::fmt::Debug for StateTreeV3 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "StateTreeV3({}, {})", self.outputs, self.state_root())
    }
}

impl<'u> FromIterator<&'u Utxo> for StateTreeV3 {
    fn from_iter<I: IntoIterator<Item = &'u Utxo>>(outputs: I) -> Self {
        let mut tree = Self::default();
        for output in outputs {
            tree.insert(output);
        }
        tree
    }
}

impl StateTreeV3 {
    pub fn len(&self) -> u64 {
        self.outputs
    }

    pub fn is_empty(&self) -> bool {
        self.outputs == 0
    }

    /// Add an output, or replace the one at the same outpoint.
    pub fn insert(&mut self, output: &Utxo) {
        let key = key_of(&output.outpoint);
        let hash = leaf_of(&key, output);
        let Some(top) = &mut self.top else {
            self.top = Some(Node::Leaf { key, hash });
            self.outputs = 1;
            return;
        };
        // Any leaf on the way of the key shows where it leaves the tree.
        let Some(split) = split(&key, top.nearest(&key)) else {
            top.replace(&key, hash);
            return;
        };
        top.join(split, key, hash);
        self.outputs += 1;
    }

    /// Whether the output was there.
    pub fn remove(&mut self, outpoint: &OutPoint) -> bool {
        let key = key_of(outpoint);
        let Some(top) = &mut self.top else {
            return false;
        };
        if top.nearest(&key) != &key {
            return false;
        }
        self.outputs -= 1;
        if matches!(top, Node::Leaf { .. }) {
            self.top = None;
        } else {
            top.cut(&key);
        }
        true
    }

    /// Hashes only what changed since the last call.
    pub fn root(&self) -> Digest32 {
        let mut hash = tagged(ROOT_DOMAIN);
        hash.update(self.outputs.to_le_bytes());
        if let Some(top) = &self.top {
            hash.update(top.hash());
        }
        hash.finalize().into()
    }

    /// The root as headers carry it.
    pub fn state_root(&self) -> StateRoot {
        hex::encode(self.root())
    }
}

impl Node {
    fn nearest(&self, key: &Digest32) -> &Digest32 {
        let mut node = self;
        loop {
            match node {
                Self::Leaf { key, .. } => return key,
                Self::Inner { bit, sides, .. } => node = &sides[bit_of(key, *bit)],
            }
        }
    }

    fn replace(&mut self, key: &Digest32, leaf: Digest32) {
        match self {
            Self::Leaf { hash, .. } => *hash = leaf,
            Self::Inner { bit, hash, sides } => {
                hash.take();
                sides[bit_of(key, *bit)].replace(key, leaf);
            }
        }
    }

    /// Add a leaf that differs from the keys here first in bit `split`.
    fn join(&mut self, split: u16, key: Digest32, leaf: Digest32) {
        if let Self::Inner { bit, hash, sides } = self {
            if *bit < split {
                hash.take();
                return sides[bit_of(&key, *bit)].join(split, key, leaf);
            }
        }
        let new = Self::Leaf { key, hash: leaf };
        let old = std::mem::replace(self, new.clone());
        let sides = if bit_of(&key, split) == 0 {
            [new, old]
        } else {
            [old, new]
        };
        *self = Self::Inner {
            bit: split,
            hash: OnceLock::new(),
            sides: Box::new(sides),
        };
    }

    /// Remove a leaf that is below this inner node.
    fn cut(&mut self, target: &Digest32) {
        let Self::Inner { bit, hash, sides } = self else {
            return;
        };
        let side = bit_of(target, *bit);
        if matches!(sides[side], Self::Inner { .. }) {
            hash.take();
            return sides[side].cut(target);
        }
        // The other side takes the place of this node.
        let empty = Self::Leaf {
            key: [0; 32],
            hash: [0; 32],
        };
        *self = std::mem::replace(&mut sides[1 - side], empty);
    }

    fn hash(&self) -> Digest32 {
        match self {
            Self::Leaf { hash, .. } => *hash,
            Self::Inner { bit, hash, sides } => *hash.get_or_init(|| {
                let mut node = tagged(NODE_DOMAIN);
                node.update(bit.to_le_bytes());
                node.update(sides[0].hash());
                node.update(sides[1].hash());
                node.finalize().into()
            }),
        }
    }
}

#[cfg(test)]
#[path = "state_tree_v3/tests.rs"]
mod tests;

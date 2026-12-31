//! An index that starts at the finality point instead of genesis.
//!
//! Every new block has the finality point P in its selected chain, so the past of P is
//! in the past of its selected parent and can never be merged again. Two things still
//! look below P: the difficulty window, and the anticone walk of GD-05, which leaves P
//! by at most K+1 selected ancestors when it compares a block beside P. It only asks
//! whether one of those ancestors or their blues is in the past of the other block, so
//! they are kept with all their descendants. Other blocks below P stay only as the bare
//! parents of kept ones.
//!
//! What is kept depends on the accepted blocks alone and not on earlier cuts.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{reject, Depth, GhostdagIndexV3, Index, Node, PRODUCTION_V3_RETARGET_WINDOW};
use crate::{
    errors::PulseError,
    header_v3::{compute_block_hash_v3, validate_block_header_v3_shape, BlockHeaderV3},
    native_ghostdag_policy_candidate_v3::CandidateWork512,
    types::BlockId,
};

/// One block of a cut with what was derived for it. The caller must authenticate it:
/// nothing here can be derived again without the history that was left out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CutBlockV3 {
    pub id: BlockId,
    pub header: BlockHeaderV3,
    below: bool,
    /// Its parents may be followed. Otherwise only its own fields are known.
    whole: bool,
    selected: Option<BlockId>,
    blue_work: [u64; 8],
    merge_blues: Vec<BlockId>,
    anticone_sizes: BTreeMap<BlockId, usize>,
}

impl CutBlockV3 {
    /// In the past of the finality point.
    pub fn is_below(&self) -> bool {
        self.below
    }
}

impl GhostdagIndexV3 {
    /// The last block of the selected chain that no accepted block can leave any more.
    pub fn finality_point(&self) -> &str {
        &self.nodes[self.point()].id
    }

    pub(crate) fn k(&self) -> usize {
        self.k
    }

    /// Whether the body of a block is still needed: it is the finality point or does not
    /// lie below it.
    pub(crate) fn keeps_body(&self, id: &str) -> bool {
        self.node(id).is_some_and(|node| !node.below)
    }

    fn point(&self) -> Index {
        self.depth.chain[self.depth.point]
    }

    /// Whether `ancestor`, which is part of the monetary order below `block`, is in the
    /// past of `block`. What a cut left out always is.
    pub(crate) fn in_view(&self, ancestor: &str, block: &str) -> bool {
        match self.by_id.get(ancestor) {
            None => self.is_cut,
            Some(&index) => self.nodes[index].below || self.is_strict_ancestor(ancestor, block),
        }
    }

    /// The finality point and the blocks whose selected chain goes through it.
    pub(super) fn followers(&self) -> BTreeSet<Index> {
        let point = self.point();
        let mut found = BTreeSet::from([point]);
        for (block, node) in self.nodes.iter().enumerate().skip(point + 1) {
            if node.selected.is_some_and(|p| found.contains(&p)) {
                found.insert(block);
            }
        }
        found
    }

    fn past_of(&self, block: Index) -> BTreeSet<Index> {
        let mut past = BTreeSet::new();
        let mut pending = vec![block];
        while let Some(next) = pending.pop() {
            for &parent in &self.nodes[next].parents {
                if past.insert(parent) {
                    pending.push(parent);
                }
            }
        }
        past
    }

    /// The same index without the history that no later block can need.
    pub(crate) fn cut(&self) -> Self {
        let point = self.point();
        let mut below = self.past_of(point);
        // Below an earlier point. A bare block does not name its parents.
        below.extend((0..point).filter(|block| self.nodes[*block].below));

        let steps = (self.k + 2).max(PRODUCTION_V3_RETARGET_WINDOW);
        let spine: Vec<Index> = self.selected_chain(point).skip(1).take(steps).collect();
        // In insertion order, so parents are marked before their children.
        let near: BTreeSet<Index> = spine
            .iter()
            .take(self.k + 2)
            .copied()
            .chain([point])
            .collect();
        let mut whole: BTreeSet<Index> = near
            .iter()
            .flat_map(|block| self.nodes[*block].merge_blues.iter().chain([block]))
            .copied()
            .collect();
        let compared = whole.clone();
        for &block in &below {
            if self.nodes[block].parents.iter().any(|p| whole.contains(p)) {
                whole.insert(block);
            }
        }

        // A block beside the point can only come back in the past of a direct parent
        // within the merge depth.
        let oldest = self.nodes[point]
            .blue_score
            .saturating_sub(self.depth.merge);
        let mut kept = BTreeSet::from([point]);
        for block in (0..self.nodes.len()).rev() {
            if below.contains(&block) || block == point {
                continue;
            }
            if self.nodes[block].blue_score >= oldest || kept.contains(&block) {
                kept.insert(block);
                kept.extend(&self.nodes[block].parents);
            }
        }
        kept.extend(&spine);
        for block in &whole {
            kept.insert(*block);
            kept.extend(&self.nodes[*block].parents);
        }
        kept.extend(&self.nodes[point].parents);

        let moved: BTreeMap<Index, Index> = kept.iter().copied().zip(0..).collect();
        let follow = |blocks: &[Index]| -> Vec<Index> {
            blocks
                .iter()
                .filter_map(|b| moved.get(b).copied())
                .collect()
        };
        let followers = self.followers();
        let on_spine: BTreeSet<Index> = spine.iter().copied().collect();
        let mut nodes = Vec::with_capacity(kept.len());
        for &old in &kept {
            let node = &self.nodes[old];
            let is_below = below.contains(&old);
            // The view of a block beside the point is never used again, and the order
            // up to the point is settled.
            let above = old != point && followers.contains(&old);
            let views = above || near.contains(&old);
            nodes.push(Node {
                id: node.id.clone(),
                header: node.header.clone(),
                parents: if is_below && !whole.contains(&old) {
                    Vec::new()
                } else {
                    follow(&node.parents)
                },
                children: node.children,
                selected: node
                    .selected
                    .filter(|parent| above || on_spine.contains(parent))
                    .filter(|_| above || old == point || on_spine.contains(&old))
                    .map(|parent| moved[&parent]),
                blue_score: node.blue_score,
                blue_work: node.blue_work,
                merge_blues: if views {
                    follow(&node.merge_blues)
                } else {
                    Vec::new()
                },
                merge_order: if !above {
                    Vec::new()
                } else {
                    node.merge_order
                        .iter()
                        .filter_map(|(block, role)| Some((*moved.get(block)?, *role)))
                        .collect()
                },
                anticone_sizes: node
                    .anticone_sizes
                    .iter()
                    .filter(|(block, _)| views && (above || compared.contains(block)))
                    .filter_map(|(block, size)| Some((*moved.get(block)?, *size)))
                    .collect(),
                below: is_below,
            });
        }
        let mut chain: Vec<Index> = spine.iter().rev().map(|block| moved[block]).collect();
        let place = chain.len();
        chain.extend(
            self.depth.chain[self.depth.point..]
                .iter()
                .map(|block| moved[block]),
        );
        Self {
            chain_id: self.chain_id.clone(),
            k: self.k,
            by_id: nodes.iter().map(|n| n.id.clone()).zip(0..).collect(),
            nodes,
            best: moved[&self.best],
            tips: self
                .tips
                .iter()
                .filter_map(|b| moved.get(b).copied())
                .collect(),
            depth: Depth {
                merge: self.depth.merge,
                finality: self.depth.finality,
                chain,
                point: place,
                newest: None,
            },
            #[cfg(test)]
            count_blues: self.count_blues,
            is_cut: self.is_cut || !below.is_empty(),
        }
    }

    /// The blocks of a cut that cannot be accepted again after its point: those below it
    /// and those beside it. In one canonical order, with parents first.
    pub(crate) fn cut_blocks(&self) -> Vec<CutBlockV3> {
        let id = |block: &Index| self.nodes[*block].id.clone();
        let (point, followers) = (self.finality_point(), self.followers());
        let mut nodes: Vec<&Node> = (0..)
            .zip(&self.nodes)
            .filter(|(block, node)| node.id == point || !followers.contains(block))
            .map(|(_, node)| node)
            .collect();
        nodes.sort_unstable_by_key(|node| {
            let group = if node.below {
                0
            } else {
                1 + u8::from(node.id != point)
            };
            (group, node.header.height, &node.id)
        });
        nodes
            .into_iter()
            .map(|node| CutBlockV3 {
                id: node.id.clone(),
                header: node.header.clone(),
                below: node.below,
                whole: !node.parents.is_empty(),
                selected: node.selected.as_ref().map(id),
                blue_work: node.blue_work.0,
                merge_blues: node.merge_blues.iter().map(id).collect(),
                anticone_sizes: node
                    .anticone_sizes
                    .iter()
                    .map(|(block, size)| (id(block), *size))
                    .collect(),
            })
            .collect()
    }

    /// Start at `point` from the blocks below it, and the point itself, of an
    /// authenticated cut.
    pub(crate) fn resume(
        chain_id: &str,
        k: usize,
        blocks: &[CutBlockV3],
        point: &str,
    ) -> Result<Self, PulseError> {
        let mut index = Self {
            chain_id: chain_id.to_owned(),
            k,
            nodes: Vec::new(),
            by_id: BTreeMap::new(),
            best: 0,
            tips: BTreeSet::new(),
            depth: Depth::new(),
            #[cfg(test)]
            count_blues: false,
            is_cut: true,
        };
        for block in blocks.iter().filter(|b| b.below || b.id == point) {
            index.push_cut(block)?;
        }
        let place = *index
            .by_id
            .get(point)
            .ok_or_else(|| reject("cut without its point"))?;
        // A block below the point is in its past, or a bare parent of one beside it.
        let past = index.past_of(place);
        let stray = |(at, node): (Index, &Node)| {
            at != place && !past.contains(&at) && !node.parents.is_empty()
        };
        if index.nodes[place].below || index.nodes.iter().enumerate().any(stray) {
            return Err(reject("cut with a block outside the past of its point"));
        }
        let mut chain: Vec<Index> = index.selected_chain(place).collect();
        chain.reverse();
        index.best = place;
        index.tips = BTreeSet::from([place]);
        index.depth.point = chain.len() - 1;
        index.depth.chain = chain;
        Ok(index)
    }

    /// Add one more block of an authenticated cut, with its derived values as they are.
    pub(crate) fn push_cut(&mut self, block: &CutBlockV3) -> Result<(), PulseError> {
        validate_block_header_v3_shape(&block.header, &self.chain_id)?;
        if compute_block_hash_v3(&block.header, &self.chain_id)? != block.id
            || self.contains(&block.id)
        {
            return Err(reject("cut block under another ID"));
        }
        let find = |id: &BlockId| {
            self.by_id
                .get(id)
                .copied()
                .ok_or_else(|| reject("cut block without its context"))
        };
        let own = self.nodes.len();
        let find_or_own = |id: &BlockId| if *id == block.id { Ok(own) } else { find(id) };
        let node = Node {
            id: block.id.clone(),
            parents: if block.whole {
                block
                    .header
                    .parents
                    .iter()
                    .map(find)
                    .collect::<Result<_, _>>()?
            } else {
                Vec::new()
            },
            // A block below the point never becomes a tip.
            children: usize::from(block.below),
            selected: block.selected.as_ref().map(find).transpose()?,
            blue_score: block.header.blue_score,
            blue_work: CandidateWork512(block.blue_work),
            merge_blues: block
                .merge_blues
                .iter()
                .map(find)
                .collect::<Result<_, _>>()?,
            merge_order: Vec::new(),
            anticone_sizes: block
                .anticone_sizes
                .iter()
                .map(|(id, size)| Ok((find_or_own(id)?, *size)))
                .collect::<Result<_, PulseError>>()?,
            header: block.header.clone(),
            below: block.below,
        };
        if !block.below {
            for &parent in &node.parents {
                self.nodes[parent].children += 1;
                self.tips.remove(&parent);
            }
            self.tips.insert(own);
        }
        self.by_id.insert(block.id.clone(), own);
        self.nodes.push(node);
        Ok(())
    }
}

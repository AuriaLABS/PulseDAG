//! How far back a new block may reach. See `docs/GD08_DEPTH_LIMITS.md`.
//!
//! - Merge depth: no direct parent has a blue score more than [`MERGE_DEPTH_V3`] below
//!   that of the selected parent. It depends on the block's own past only, so all nodes
//!   agree.
//! - Finality depth: the selected chain of a new block goes through the finality point,
//!   the last block of the node's own selected chain that lies [`FINALITY_DEPTH_V3`]
//!   below its tip. It depends on what the node saw, so two parts of a network that mine
//!   apart for longer than that never join again by themselves.

use super::{reject, GhostdagIndexV3, Index, PROVISIONAL_MAX_MERGE_SET_V3};
use crate::{errors::PulseError, types::BlockId};

/// Ten minutes at eight blocks per second. Approved for the GD-08 study only.
pub const MERGE_DEPTH_V3: u64 = 4_800;
/// One hour at eight blocks per second. Approved for the GD-08 study only.
pub const FINALITY_DEPTH_V3: u64 = 28_800;

// Otherwise a valid block could merge one that finality refuses.
const _: () = assert!(FINALITY_DEPTH_V3 > MERGE_DEPTH_V3 + PROVISIONAL_MAX_MERGE_SET_V3 as u64);

#[derive(Debug, Clone)]
pub(super) struct Depth {
    pub(super) merge: u64,
    pub(super) finality: u64,
    /// The selected chain of the last settled tip, from genesis or from the first block
    /// that a cut kept.
    pub(super) chain: Vec<Index>,
    /// Place of the finality point in `chain`. It never goes back.
    pub(super) point: usize,
    /// The newest block and the place where its selected chain leaves `chain`. The next
    /// block of a long branch then needs no walk to the fork.
    pub(super) newest: Option<(Index, usize)>,
}

impl Depth {
    pub fn new() -> Self {
        Self {
            merge: MERGE_DEPTH_V3,
            finality: FINALITY_DEPTH_V3,
            chain: vec![0],
            point: 0,
            newest: None,
        }
    }
}

impl GhostdagIndexV3 {
    #[cfg(test)]
    pub(crate) fn limit_depth(&mut self, merge: u64, finality: u64) {
        assert!(merge < finality && self.nodes.len() == 1);
        self.depth.merge = merge;
        self.depth.finality = finality;
    }

    #[cfg(test)]
    pub(crate) fn set_depth(&mut self, merge: u64, finality: u64) {
        self.depth.merge = merge;
        self.depth.finality = finality;
    }

    /// Whether a block with these parents would avoid the finality point of this node.
    /// That says nothing about whoever sent it. Unknown parents are left out.
    pub fn avoids_finality(&self, parents: &[BlockId]) -> bool {
        parents
            .iter()
            .filter_map(|id| self.by_id.get(id).copied())
            .max_by(|a, b| self.priority(*a, *b))
            .is_some_and(|selected| self.check_finality(selected).is_err())
    }

    pub(super) fn check_merge_depth(
        &self,
        parents: &[Index],
        selected: Index,
    ) -> Result<(), PulseError> {
        let floor = self.nodes[selected]
            .blue_score
            .saturating_sub(self.depth.merge);
        if parents.iter().any(|p| self.nodes[*p].blue_score < floor) {
            return Err(reject("direct parent below the merge depth"));
        }
        Ok(())
    }

    /// The place where the selected chain that ends in `selected` leaves the settled one.
    pub(super) fn check_finality(&self, selected: Index) -> Result<usize, PulseError> {
        let depth = &self.depth;
        // Every chain goes through genesis.
        if depth.point == 0 {
            return Ok(0);
        }
        let floor = self.nodes[depth.chain[depth.point]].blue_score;
        for block in self.selected_chain(selected) {
            let place = match depth.newest {
                Some((newest, place)) if newest == block => Some(place),
                _ => self.settled_place(block),
            };
            if let Some(place) = place {
                if place >= depth.point {
                    return Ok(place);
                }
                break;
            }
            // Scores fall on the way down, so the fork lies below the finality point.
            if self.nodes[block].blue_score <= floor {
                break;
            }
        }
        Err(reject("selected chain avoids the finality point"))
    }

    /// Scores are unique within a chain, so they find a block in it.
    fn settled_place(&self, block: Index) -> Option<usize> {
        let score = self.nodes[block].blue_score;
        self.depth
            .chain
            .binary_search_by_key(&score, |index| self.nodes[*index].blue_score)
            .ok()
            .filter(|place| self.depth.chain[*place] == block)
    }

    /// Remember where the newest inserted block leaves the settled chain.
    pub(super) fn note_newest(&mut self, place: usize) {
        self.depth.newest = Some((self.nodes.len() - 1, place));
    }

    pub(super) fn forget_newest(&mut self) {
        self.depth.newest = None;
    }

    /// Follow the selected tip. The caller has accepted its block for good.
    pub(crate) fn settle(&mut self) {
        let mut added = Vec::new();
        let mut joint = 0;
        for block in self.selected_chain(self.best) {
            if let Some(place) = self.settled_place(block) {
                joint = place;
                break;
            }
            added.push(block);
        }
        let floor = self.nodes[self.best]
            .blue_score
            .saturating_sub(self.depth.finality);
        let depth = &mut self.depth;
        depth.chain.truncate(joint + 1);
        depth.chain.extend(added.into_iter().rev());
        while depth
            .chain
            .get(depth.point + 1)
            .is_some_and(|next| self.nodes[*next].blue_score <= floor)
        {
            depth.point += 1;
        }
        depth.newest = None;
    }
}

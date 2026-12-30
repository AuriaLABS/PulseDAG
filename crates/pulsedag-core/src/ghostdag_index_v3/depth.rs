//! Candidate limits on how far back a new block may reach.
//!
//! PROPOSAL ONLY: no caller outside the tests sets them. See
//! `docs/GD08_FINALITY_DEPTH_PROPOSAL_20261230.md`.
//!
//! - Merge depth: no direct parent has a blue score more than `merge` below that of the
//!   selected parent. It depends on the block's own past only, so all nodes agree.
//! - Finality depth: the selected chain of a new block goes through the finality point,
//!   the last block of the node's own selected chain that lies `finality` below its tip.
//!   It depends on what the node saw, so two parts of a network can disagree for good.

use super::{reject, GhostdagIndexV3, Index};
use crate::errors::PulseError;

#[derive(Debug, Clone)]
pub(super) struct Depth {
    merge: u64,
    finality: u64,
    /// The selected chain of the last settled tip, from genesis.
    chain: Vec<Index>,
    /// Place of the finality point in `chain`. It never goes back.
    point: usize,
}

impl GhostdagIndexV3 {
    #[cfg(test)]
    pub(crate) fn limit_depth(&mut self, merge: u64, finality: u64) {
        assert!(merge < finality && self.nodes.len() == 1);
        self.depth = Some(Depth {
            merge,
            finality,
            chain: vec![0],
            point: 0,
        });
    }

    pub(super) fn check_merge_depth(
        &self,
        parents: &[Index],
        selected: Index,
    ) -> Result<(), PulseError> {
        let Some(depth) = &self.depth else {
            return Ok(());
        };
        let floor = self.nodes[selected].blue_score.saturating_sub(depth.merge);
        if parents.iter().any(|p| self.nodes[*p].blue_score < floor) {
            return Err(reject("direct parent below the merge depth"));
        }
        Ok(())
    }

    pub(super) fn check_finality(&self, selected: Index) -> Result<(), PulseError> {
        let Some(depth) = &self.depth else {
            return Ok(());
        };
        let point = depth.chain[depth.point];
        let floor = self.nodes[point].blue_score;
        for block in self.selected_chain(selected) {
            // Scores rise along a selected chain. The walk ends at the fork.
            if self.nodes[block].blue_score < floor {
                break;
            }
            if self.on_settled_chain(depth, block) {
                return Ok(());
            }
        }
        Err(reject("selected chain avoids the finality point"))
    }

    /// Scores are unique within a chain, so they find a block in it.
    fn on_settled_chain(&self, depth: &Depth, block: Index) -> bool {
        let score = self.nodes[block].blue_score;
        depth
            .chain
            .binary_search_by_key(&score, |index| self.nodes[*index].blue_score)
            .is_ok_and(|place| depth.chain[place] == block)
    }

    /// Follow the selected tip once its block is accepted for good.
    pub(crate) fn settle(&mut self) {
        let Some(mut depth) = self.depth.take() else {
            return;
        };
        let added: Vec<Index> = self
            .selected_chain(self.best)
            .take_while(|block| !self.on_settled_chain(&depth, *block))
            .collect();
        let joint = added
            .last()
            .map_or(Some(self.best), |block| self.nodes[*block].selected);
        while depth.chain.last().copied() != joint && depth.chain.len() > 1 {
            depth.chain.pop();
        }
        depth.chain.extend(added.into_iter().rev());
        let floor = self.nodes[self.best]
            .blue_score
            .saturating_sub(depth.finality);
        while depth
            .chain
            .get(depth.point + 1)
            .is_some_and(|next| self.nodes[*next].blue_score <= floor)
        {
            depth.point += 1;
        }
        self.depth = Some(depth);
    }
}

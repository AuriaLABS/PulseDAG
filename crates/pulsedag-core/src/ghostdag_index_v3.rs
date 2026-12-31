//! Incremental GHOSTDAG index for native v3, rules GD-02 to GD-07 (#1309, #1410).
//!
//! The study replays rebuild the complete history for every answer, so they stop at 32
//! or 128 headers. This index derives one block from its recent DAG region only and
//! gives the same result: selected parent, merge set, colors, score, work, difficulty
//! and GD-08 order. Its history has no length limit.
//!
//! Every entry is final when inserted, because all of it depends on the block's own
//! past only. Entries are kept in insertion order, so parents always precede children.
//!
//! The caller still owes the local clock check, bodies and persistence. The parent and
//! merge-set limits are provisional resource budgets, not frozen public parameters.

use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, BinaryHeap},
};

use crate::{
    errors::PulseError,
    header_v3::{compute_block_hash_v3, validate_block_header_v3_shape, BlockHeaderV3},
    native_gd08_order_kernel_v3::DormantGd08Role,
    native_ghostdag_policy_candidate_v3::{scaled_work, CandidateWork512},
    pow_v3::pulsehash_cpu_study::CpuProfile,
    retarget_v3::{
        expected_difficulty_for_pulsehash_d8_window_ns, V3RetargetSample,
        PRODUCTION_V3_RETARGET_WINDOW,
    },
    types::BlockId,
};

/// GD-02: K=32 and up to eight direct parents.
pub const GHOSTDAG_K_V3: usize = 32;
pub const MAX_DIRECT_PARENTS_V3: usize = 8;
/// Provisional limit on the blocks one header may merge besides its selected past.
pub const PROVISIONAL_MAX_MERGE_SET_V3: usize = 256;
/// Tips considered for one mining template. A local work bound, not a consensus rule.
const MAX_MINING_CANDIDATES: usize = 32;

fn reject(reason: impl Into<String>) -> PulseError {
    PulseError::InvalidBlock(format!("native v3 GHOSTDAG index: {}", reason.into()))
}

type Index = usize;

#[derive(Debug, Clone)]
struct Node {
    id: BlockId,
    header: BlockHeaderV3,
    parents: Vec<Index>,
    /// Accepted blocks that name this one as a direct parent.
    children: usize,
    selected: Option<Index>,
    blue_score: u64,
    blue_work: CandidateWork512,
    merge_blues: Vec<Index>,
    /// Merge set in GD-08 order, without the block itself.
    merge_order: Vec<(Index, DormantGd08Role)>,
    /// Blue anticone sizes that this block added or changed. The value of a blue in
    /// the view of a block is the first one found down its selected chain.
    anticone_sizes: BTreeMap<Index, usize>,
    /// In the past of the finality point that this index starts at. See `cut`.
    below: bool,
}

/// Everything GHOSTDAG derives for one header from its parents.
struct Derived {
    parents: Vec<Index>,
    selected: Index,
    height: u64,
    blue_score: u64,
    /// Work of the selected parent and merged blues, without the block's own credit.
    inherited_work: CandidateWork512,
    expected_bits: u32,
    merge_blues: Vec<Index>,
    merge_order: Vec<(Index, DormantGd08Role)>,
    anticone_sizes: BTreeMap<Index, usize>,
}

/// Header fields a miner must commit to for a set of parents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhostdagTemplateV3 {
    pub selected_parent: BlockId,
    pub height: u64,
    pub blue_score: u64,
    pub expected_bits: u32,
}

/// Parents and earliest valid timestamp for the next locally mined block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MiningParentsV3 {
    pub parents: Vec<BlockId>,
    pub timestamp_ns: u64,
    pub height: u64,
}

#[derive(Debug, Clone)]
pub struct GhostdagIndexV3 {
    chain_id: String,
    k: usize,
    nodes: Vec<Node>,
    by_id: BTreeMap<BlockId, Index>,
    best: Index,
    /// Blocks without children.
    tips: BTreeSet<Index>,
    depth: Depth,
    /// Trial of another difficulty rule.
    #[cfg(test)]
    count_blues: bool,
    /// Older history was left out.
    is_cut: bool,
}

mod cut;
mod depth;
pub use cut::CutBlockV3;
use depth::Depth;
pub use depth::{FINALITY_DEPTH_V3, MERGE_DEPTH_V3};

impl GhostdagIndexV3 {
    /// `genesis` must already be the locally pinned header.
    pub fn new(chain_id: &str, genesis: &BlockHeaderV3, k: usize) -> Result<Self, PulseError> {
        if genesis.height != 0 || genesis.blue_score != 0 || !genesis.parents.is_empty() {
            return Err(reject("invalid genesis header"));
        }
        let id = compute_block_hash_v3(genesis, chain_id)?;
        Ok(Self {
            chain_id: chain_id.to_owned(),
            k,
            by_id: BTreeMap::from([(id.clone(), 0)]),
            nodes: vec![Node {
                id,
                header: genesis.clone(),
                parents: Vec::new(),
                children: 0,
                selected: None,
                blue_score: 0,
                blue_work: CandidateWork512::default(),
                merge_blues: Vec::new(),
                merge_order: Vec::new(),
                anticone_sizes: BTreeMap::from([(0, 0)]),
                below: false,
            }],
            best: 0,
            tips: BTreeSet::from([0]),
            depth: Depth::new(),
            #[cfg(test)]
            count_blues: false,
            is_cut: false,
        })
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Never true: genesis is always present.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn contains(&self, id: &str) -> bool {
        self.by_id.contains_key(id)
    }

    pub fn header(&self, id: &str) -> Option<&BlockHeaderV3> {
        self.node(id).map(|node| &node.header)
    }

    pub fn selected_parent(&self, id: &str) -> Option<&str> {
        let selected = self.node(id)?.selected?;
        Some(&self.nodes[selected].id)
    }

    /// Best block under GD-04 among all inserted ones. Any descendant has more work, so
    /// it is always a tip, and it does not depend on arrival order.
    pub fn selected_tip(&self) -> &str {
        &self.nodes[self.best].id
    }

    /// The blocks that `id` appends to its selected parent's GD-08 order: its merge set,
    /// parents first with blues before reds and then smallest ID, and finally itself.
    pub fn order_tail(&self, id: &str) -> Option<Vec<(&str, DormantGd08Role)>> {
        let node = self.node(id)?;
        let mut tail: Vec<_> = node
            .merge_order
            .iter()
            .map(|(index, role)| (self.nodes[*index].id.as_str(), *role))
            .collect();
        tail.push((&node.id, DormantGd08Role::Selected));
        Some(tail)
    }

    /// Whether `ancestor` is a strict ancestor of `block`. Unknown blocks have no past.
    pub fn is_strict_ancestor(&self, ancestor: &str, block: &str) -> bool {
        match (self.by_id.get(ancestor), self.by_id.get(block)) {
            (Some(&a), Some(&b)) => self.in_past(a, b),
            _ => false,
        }
    }

    pub fn template(
        &self,
        parents: &[BlockId],
        timestamp_ns: u64,
    ) -> Result<GhostdagTemplateV3, PulseError> {
        let derived = self.derive(parents, timestamp_ns)?;
        Ok(GhostdagTemplateV3 {
            selected_parent: self.nodes[derived.selected].id.clone(),
            height: derived.height,
            blue_score: derived.blue_score,
            expected_bits: derived.expected_bits,
        })
    }

    /// Choose what the next local block should build on: the selected tip, which GD-04
    /// then selects again, and as many other tips as it may merge, best first. A tip
    /// that does not fit is left for a later block. `now_ns` is only raised when the
    /// selected tip is not older.
    pub fn mining_parents(&self, now_ns: u64) -> Result<MiningParentsV3, PulseError> {
        let best = &self.nodes[self.best];
        let earliest = best
            .header
            .timestamp_ns
            .checked_add(1)
            .ok_or_else(|| reject("timestamp overflow"))?;
        let timestamp_ns = now_ns.max(earliest);
        let mut parents = vec![best.id.clone()];
        let mut height = self.derive(&parents, timestamp_ns)?.height;
        let mut others: Vec<Index> = self
            .tips
            .iter()
            .copied()
            .filter(|tip| *tip != self.best)
            .collect();
        others.sort_unstable_by(|a, b| self.priority(*b, *a));
        for tip in others.into_iter().take(MAX_MINING_CANDIDATES) {
            if parents.len() == MAX_DIRECT_PARENTS_V3 {
                break;
            }
            parents.push(self.nodes[tip].id.clone());
            match self.derive(&parents, timestamp_ns) {
                Ok(derived) => height = derived.height,
                Err(_) => {
                    parents.pop();
                }
            }
        }
        parents.sort_unstable();
        Ok(MiningParentsV3 {
            parents,
            timestamp_ns,
            height,
        })
    }

    /// Verify and insert one solved header. Cheap structure and context checks come
    /// before the proof. On error the index is unchanged.
    pub fn insert(
        &mut self,
        profile: &CpuProfile,
        header: &BlockHeaderV3,
    ) -> Result<BlockId, PulseError> {
        if profile.chain_id() != self.chain_id {
            return Err(reject("proof profile belongs to another chain"));
        }
        let derived = self.check_header(header)?;
        let id = profile
            .verify_header(header, derived.expected_bits)?
            .block_hash;
        let place = self.check_finality(derived.selected)?;
        let id = self.push(id, header, derived)?;
        self.note_newest(place);
        Ok(id)
    }

    /// Insert a header without its proof, only to evaluate a draft. The caller must
    /// remove it again with [`Self::undo_insert`].
    pub(crate) fn insert_unsolved(
        &mut self,
        header: &BlockHeaderV3,
    ) -> Result<BlockId, PulseError> {
        let derived = self.check_header(header)?;
        self.push(
            compute_block_hash_v3(header, &self.chain_id)?,
            header,
            derived,
        )
    }

    /// Remove the newest block, which has no descendants yet, and restore the selected
    /// tip that preceded it.
    pub(crate) fn undo_insert(&mut self, id: &str, tip: &str) -> Result<(), PulseError> {
        let newest = self.nodes.len() - 1;
        let best = self.by_id.get(tip).copied();
        match best {
            Some(best) if newest > 0 && best < newest && self.nodes[newest].id == id => {
                let removed = self.nodes.pop();
                for parent in removed.into_iter().flat_map(|node| node.parents) {
                    self.nodes[parent].children -= 1;
                    if self.nodes[parent].children == 0 {
                        self.tips.insert(parent);
                    }
                }
                self.tips.remove(&newest);
                self.by_id.remove(id);
                self.forget_newest();
                self.best = best;
                Ok(())
            }
            _ => Err(reject("only the newest block can be removed")),
        }
    }

    fn check_header(&self, header: &BlockHeaderV3) -> Result<Derived, PulseError> {
        validate_block_header_v3_shape(header, &self.chain_id)?;
        let derived = self.derive(&header.parents, header.timestamp_ns)?;
        self.check_finality(derived.selected)?;
        if header.height != derived.height {
            return Err(reject("height mismatch"));
        }
        if header.blue_score != derived.blue_score {
            return Err(reject("blue score mismatch"));
        }
        if header.difficulty != derived.expected_bits {
            return Err(reject("unexpected difficulty bits"));
        }
        Ok(derived)
    }

    fn push(
        &mut self,
        id: BlockId,
        header: &BlockHeaderV3,
        derived: Derived,
    ) -> Result<BlockId, PulseError> {
        if self.contains(&id) {
            return Err(reject("duplicate block"));
        }
        let blue_work = derived
            .inherited_work
            .checked_add(scaled_work(header.difficulty)?)?;
        let index = self.nodes.len();
        let mut anticone_sizes = derived.anticone_sizes;
        // The block descends from every blue of its past.
        anticone_sizes.insert(index, 0);
        for &parent in &derived.parents {
            self.nodes[parent].children += 1;
            self.tips.remove(&parent);
        }
        self.tips.insert(index);
        self.nodes.push(Node {
            id: id.clone(),
            header: header.clone(),
            parents: derived.parents,
            children: 0,
            selected: Some(derived.selected),
            blue_score: derived.blue_score,
            blue_work,
            merge_blues: derived.merge_blues,
            merge_order: derived.merge_order,
            anticone_sizes,
            below: false,
        });
        self.by_id.insert(id.clone(), index);
        if self.priority(index, self.best) == Ordering::Greater {
            self.best = index;
        }
        Ok(id)
    }

    fn node(&self, id: &str) -> Option<&Node> {
        self.by_id.get(id).map(|index| &self.nodes[*index])
    }

    /// GD-04: work, score, height, then the smallest ID.
    fn priority(&self, a: Index, b: Index) -> Ordering {
        let (left, right) = (&self.nodes[a], &self.nodes[b]);
        left.blue_work
            .compare(&right.blue_work)
            .then_with(|| left.blue_score.cmp(&right.blue_score))
            .then_with(|| left.header.height.cmp(&right.header.height))
            .then_with(|| right.id.cmp(&left.id))
    }

    /// Strict ancestry. The walk never goes below the wanted block's height.
    fn in_past(&self, ancestor: Index, block: Index) -> bool {
        let floor = self.nodes[ancestor].header.height;
        let mut pending = vec![block];
        let mut visited = BTreeSet::new();
        while let Some(next) = pending.pop() {
            for &parent in &self.nodes[next].parents {
                if parent == ancestor {
                    return true;
                }
                if parent > ancestor
                    && self.nodes[parent].header.height > floor
                    && visited.insert(parent)
                {
                    pending.push(parent);
                }
            }
        }
        false
    }

    /// Union of the parents' inclusive pasts minus the selected one's (GD-05).
    ///
    /// Blocks are visited newest first. All children of a block are newer, so both marks
    /// are complete when it is reached, and the walk ends once no visited block is
    /// outside the selected past.
    fn merge_set(&self, parents: &[Index], selected: Index) -> Result<BTreeSet<Index>, PulseError> {
        let mut in_selected: BTreeMap<Index, bool> = BTreeMap::new();
        let mut queue = BinaryHeap::new();
        let mut open = 0_usize;
        for &parent in parents {
            in_selected.insert(parent, parent == selected);
            open += usize::from(parent != selected);
            queue.push(parent);
        }
        let mut merged = BTreeSet::new();
        while open > 0 {
            let block = queue.pop().ok_or_else(|| reject("incomplete merge walk"))?;
            let covered = in_selected[&block];
            if !covered {
                open -= 1;
                merged.insert(block);
                if merged.len() > PROVISIONAL_MAX_MERGE_SET_V3 {
                    return Err(reject("merge set exceeds the provisional budget"));
                }
            }
            for &parent in &self.nodes[block].parents {
                match in_selected.get_mut(&parent) {
                    // Its whole past is covered as well.
                    None if self.nodes[parent].below => {}
                    None => {
                        in_selected.insert(parent, covered);
                        open += usize::from(!covered);
                        queue.push(parent);
                    }
                    Some(mark) => {
                        if covered && !*mark {
                            *mark = true;
                            open -= 1;
                        }
                    }
                }
            }
        }
        Ok(merged)
    }

    fn selected_chain(&self, from: Index) -> impl Iterator<Item = Index> + '_ {
        std::iter::successors(Some(from), |index| self.nodes[*index].selected)
    }

    /// Blues in the view of `selected` that are incomparable with `candidate`, a block
    /// outside its past. Stops as soon as there are more than K.
    ///
    /// Every chain block outside the candidate's past counts itself, so the chain walk
    /// takes at most K+1 steps. Below the first chain block inside that past, every
    /// blue is inside it too.
    fn incomparable_blues(&self, selected: Index, candidate: Index) -> Vec<Index> {
        let mut found = Vec::new();
        for block in self.selected_chain(selected) {
            if self.in_past(block, candidate) {
                break;
            }
            found.push(block);
            found.extend(
                self.nodes[block]
                    .merge_blues
                    .iter()
                    .filter(|blue| !self.in_past(**blue, candidate)),
            );
            if found.len() > self.k {
                break;
            }
        }
        found
    }

    fn derive(&self, parent_ids: &[BlockId], timestamp_ns: u64) -> Result<Derived, PulseError> {
        if parent_ids.is_empty() || parent_ids.len() > MAX_DIRECT_PARENTS_V3 {
            return Err(reject("direct parent count"));
        }
        let parents = parent_ids
            .iter()
            .map(|id| {
                self.by_id
                    .get(id)
                    .copied()
                    .ok_or_else(|| reject("missing parent"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let selected = parents
            .iter()
            .copied()
            .max_by(|a, b| self.priority(*a, *b))
            .ok_or_else(|| reject("missing parent"))?;
        // Everything below the point is in the past of whatever may be selected.
        if parents.iter().any(|parent| self.nodes[*parent].below) {
            return Err(reject("direct parent below the finality point"));
        }
        // Before the walks below, which reach down to the oldest parent.
        self.check_merge_depth(&parents, selected)?;
        for (position, &a) in parents.iter().enumerate() {
            if self.nodes[a].header.timestamp_ns >= timestamp_ns {
                return Err(reject("timestamp does not follow every parent"));
            }
            for &b in &parents[position + 1..] {
                if a == b || self.in_past(a, b) || self.in_past(b, a) {
                    return Err(reject("direct parents do not form an antichain"));
                }
            }
        }
        let height = parents
            .iter()
            .map(|parent| self.nodes[*parent].header.height)
            .max()
            .and_then(|height| height.checked_add(1))
            .ok_or_else(|| reject("height overflow"))?;

        let merged = self.merge_set(&parents, selected)?;
        let mut sizes: BTreeMap<Index, usize> = BTreeMap::new();
        let mut blues: Vec<Index> = Vec::new();
        let mut roles: BTreeMap<Index, DormantGd08Role> = BTreeMap::new();
        let mut remaining = merged;
        while !remaining.is_empty() {
            let next = self
                .ready(&remaining)
                .max_by(|a, b| self.priority(*a, *b))
                .ok_or_else(|| reject("cyclic merge set"))?;
            remaining.remove(&next);
            let mut rivals = self.incomparable_blues(selected, next);
            rivals.extend(blues.iter().filter(|blue| !self.in_past(**blue, next)));
            let mut role = DormantGd08Role::MergeRed;
            if rivals.len() <= self.k {
                let mut updated = Vec::with_capacity(rivals.len());
                for &rival in &rivals {
                    let size = sizes
                        .get(&rival)
                        .copied()
                        .or_else(|| {
                            self.selected_chain(selected)
                                .find_map(|block| self.nodes[block].anticone_sizes.get(&rival))
                                .copied()
                        })
                        .ok_or_else(|| reject("missing blue anticone size"))?;
                    updated.push((rival, size + 1));
                }
                if updated.iter().all(|(_, size)| *size <= self.k) {
                    sizes.extend(updated);
                    sizes.insert(next, rivals.len());
                    blues.push(next);
                    role = DormantGd08Role::MergeBlue;
                }
            }
            roles.insert(next, role);
        }

        // GD-08 rule 1 uses role and ID, not the coloring priority.
        let mut remaining: BTreeSet<Index> = roles.keys().copied().collect();
        let mut merge_order = Vec::with_capacity(remaining.len());
        while !remaining.is_empty() {
            let next = self
                .ready(&remaining)
                .min_by_key(|index| (roles[index], &self.nodes[*index].id))
                .ok_or_else(|| reject("cyclic merge set"))?;
            remaining.remove(&next);
            merge_order.push((next, roles[&next]));
        }

        let parent = &self.nodes[selected];
        let blue_score = parent
            .blue_score
            .checked_add(1)
            .and_then(|score| score.checked_add(blues.len() as u64))
            .ok_or_else(|| reject("blue score overflow"))?;
        let mut inherited_work = parent.blue_work;
        for blue in &blues {
            inherited_work =
                inherited_work.checked_add(scaled_work(self.nodes[*blue].header.difficulty)?)?;
        }
        #[cfg_attr(not(test), allow(unused_mut))]
        let mut samples: Vec<_> = self
            .selected_chain(selected)
            .take(PRODUCTION_V3_RETARGET_WINDOW)
            .map(|index| V3RetargetSample {
                timestamp_ns: self.nodes[index].header.timestamp_ns,
                bits: self.nodes[index].header.difficulty,
            })
            .collect();
        #[cfg(test)]
        if self.count_blues && samples.len() > 1 {
            // The mean time for each blue block, instead of each selected one.
            let last = self
                .selected_chain(selected)
                .take(samples.len())
                .last()
                .unwrap_or(selected);
            let blues = parent.blue_score - self.nodes[last].blue_score;
            let time = samples[0].timestamp_ns - samples[samples.len() - 1].timestamp_ns;
            samples.truncate(2);
            samples[1].timestamp_ns = samples[0].timestamp_ns - (time / blues).max(1);
        }
        let expected_bits = expected_difficulty_for_pulsehash_d8_window_ns(&samples)
            .map_err(|error| reject(format!("difficulty window: {error:?}")))?
            .expected_bits;
        Ok(Derived {
            parents,
            selected,
            height,
            blue_score,
            inherited_work,
            expected_bits,
            merge_blues: blues,
            merge_order,
            anticone_sizes: sizes,
        })
    }

    fn ready<'s>(&'s self, remaining: &'s BTreeSet<Index>) -> impl Iterator<Item = Index> + 's {
        remaining.iter().copied().filter(move |index| {
            self.nodes[*index]
                .parents
                .iter()
                .all(|parent| !remaining.contains(parent))
        })
    }
}

#[cfg(test)]
#[path = "ghostdag_index_v3/cadence_tests.rs"]
mod cadence_tests;
#[cfg(test)]
#[path = "ghostdag_index_v3/cut_tests.rs"]
mod cut_tests;
#[cfg(test)]
#[path = "ghostdag_index_v3/tests.rs"]
pub(crate) mod tests;

//! Evidence that a missing parent is worth a registered (budget-exempt)
//! generic GetBlock request (#1684).
//!
//! Orphans enter the pool before their PoW can be checked against consensus
//! (that needs the parents), and PoW at the claimed difficulty alone is
//! nearly free near the PoW limit. A parent therefore only counts as a
//! dependency when at least one orphan child that needs it carries:
//!
//! 1. a difficulty no easier than the local selected tip's expected
//!    difficulty relaxed by `DEPENDENCY_EVIDENCE_MAX_EASIER_TARGET_SHIFT`
//!    bits (the child's target may be at most 2^shift times the local
//!    expected target), and
//! 2. valid PoW at that difficulty, evaluated for the protocol in force
//!    (legacy v1 or chain-bound activated v2).
//!
//! Faking a child then costs real hash power, a bounded fraction of an
//! honest block. A parent without such evidence is still requested, only
//! unregistered, so its answer stays inside the inbound block budget.

use pulsedag_core::pow::{target_from_bits, PowTarget};
use pulsedag_core::state::ChainState;
use pulsedag_core::types::BlockHeader;
use pulsedag_core::{
    expected_difficulty, validate_pow_for_protocol, validate_pow_header, ProtocolActivationIdentity,
};

/// A child's target may be at most `2^4 = 16` times the local expected
/// target. This tolerates a large drop in network difficulty relative to
/// a lagging local tip, while keeping a fabricated child's cost at no less
/// than 1/16 of an honest block's expected work. Provisional: tune with
/// multi-node evidence.
pub const DEPENDENCY_EVIDENCE_MAX_EASIER_TARGET_SHIFT: u32 = 4;

/// `target << shift`, saturating at the all-ones target.
fn target_shl_saturating(target: &PowTarget, shift: u32) -> PowTarget {
    let mut value = *target;
    for _ in 0..shift {
        if value[0] & 0x80 != 0 {
            return [0xff; 32];
        }
        let mut carry = 0u8;
        for byte in value.iter_mut().rev() {
            let next_carry = *byte >> 7;
            *byte = (*byte << 1) | carry;
            carry = next_carry;
        }
    }
    value
}

/// Whether `bits` is no easier than the local expected difficulty relaxed by
/// `DEPENDENCY_EVIDENCE_MAX_EASIER_TARGET_SHIFT`. Targets are big-endian, so
/// byte-wise comparison is numeric comparison.
fn difficulty_meets_floor(expected_bits: u32, bits: u32) -> bool {
    let floor = target_shl_saturating(
        &target_from_bits(expected_bits),
        DEPENDENCY_EVIDENCE_MAX_EASIER_TARGET_SHIFT,
    );
    target_from_bits(bits) <= floor
}

/// Whether `header` is evidence for registering requests for its parents:
/// difficulty floor first (cheap), then PoW for the protocol in force.
fn header_carries_dependency_evidence(
    state: &ChainState,
    identity: Option<&ProtocolActivationIdentity>,
    expected_bits: u32,
    header: &BlockHeader,
) -> bool {
    if !difficulty_meets_floor(expected_bits, header.difficulty) {
        return false;
    }
    match identity {
        Some(identity) => validate_pow_for_protocol(header, state, identity).is_ok(),
        None => validate_pow_header(header).is_ok(),
    }
}

/// Whether `header` (a received block that needs its parents) is evidence
/// for registering requests for those parents.
pub fn header_is_dependency_evidence(
    state: &ChainState,
    identity: Option<&ProtocolActivationIdentity>,
    header: &BlockHeader,
) -> bool {
    header_carries_dependency_evidence(state, identity, expected_difficulty(state), header)
}

/// Whether some orphan that needs `parent` carries dependency evidence.
pub fn parent_has_dependency_evidence(
    state: &ChainState,
    identity: Option<&ProtocolActivationIdentity>,
    parent: &str,
) -> bool {
    parent_has_dependency_evidence_at(state, identity, expected_difficulty(state), parent)
}

/// `parent_has_dependency_evidence` with an explicit local expected
/// difficulty (the selected tip's expected bits).
fn parent_has_dependency_evidence_at(
    state: &ChainState,
    identity: Option<&ProtocolActivationIdentity>,
    expected_bits: u32,
    parent: &str,
) -> bool {
    state
        .orphan_parent_index
        .get(parent)
        .into_iter()
        .flatten()
        .filter_map(|child| state.orphan_blocks.get(child))
        .any(|child| {
            header_carries_dependency_evidence(state, identity, expected_bits, &child.header)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulsedag_core::genesis::init_chain_state;
    use pulsedag_core::mine_header;
    use pulsedag_core::pow::bits_from_target;
    use pulsedag_core::retarget::CONSENSUS_POW_LIMIT_BITS;
    use pulsedag_core::types::{compute_block_hash, Block};

    #[test]
    fn target_shift_doubles_and_saturates() {
        let mut one = [0u8; 32];
        one[31] = 1;
        let mut sixteen = [0u8; 32];
        sixteen[31] = 16;
        assert_eq!(target_shl_saturating(&one, 4), sixteen);
        let mut carry = [0u8; 32];
        carry[31] = 0x80;
        let mut carried = [0u8; 32];
        carried[30] = 1;
        assert_eq!(target_shl_saturating(&carry, 1), carried);
        let mut high = [0u8; 32];
        high[0] = 0x40;
        assert_eq!(target_shl_saturating(&high, 2), [0xff; 32]);
    }

    /// An expected difficulty well below the PoW limit, so the relaxed
    /// floor does not saturate.
    const HARD_EXPECTED_BITS: u32 = 0x1d00_ffff;

    fn shifted_bits(bits: u32, harder: bool, shift: u32) -> u32 {
        let mut target = target_from_bits(bits);
        if harder {
            for _ in 0..shift {
                let mut carry = 0u8;
                for byte in target.iter_mut() {
                    let next = *byte & 1;
                    *byte = (*byte >> 1) | (carry << 7);
                    carry = next;
                }
            }
        } else {
            target = target_shl_saturating(&target, shift);
        }
        bits_from_target(&target)
    }

    #[test]
    fn difficulty_floor_accepts_harder_and_bounded_easier_children() {
        let expected = HARD_EXPECTED_BITS;
        let floor = target_shl_saturating(
            &target_from_bits(expected),
            DEPENDENCY_EVIDENCE_MAX_EASIER_TARGET_SHIFT,
        );
        assert_ne!(floor, [0xff; 32], "fixture must not saturate");
        assert!(difficulty_meets_floor(expected, expected));
        assert!(difficulty_meets_floor(
            expected,
            shifted_bits(expected, true, 8)
        ));
        assert!(difficulty_meets_floor(
            expected,
            shifted_bits(expected, false, DEPENDENCY_EVIDENCE_MAX_EASIER_TARGET_SHIFT)
        ));
        assert!(!difficulty_meets_floor(
            expected,
            shifted_bits(
                expected,
                false,
                DEPENDENCY_EVIDENCE_MAX_EASIER_TARGET_SHIFT + 1
            )
        ));
        // A child at the PoW limit (nearly free PoW) is not evidence.
        assert!(!difficulty_meets_floor(expected, CONSENSUS_POW_LIMIT_BITS));
        // On a chain still at the PoW limit everything passes the floor; the
        // PoW check alone applies there.
        assert!(difficulty_meets_floor(
            CONSENSUS_POW_LIMIT_BITS,
            CONSENSUS_POW_LIMIT_BITS
        ));
    }

    #[test]
    fn cheap_child_at_pow_limit_is_not_evidence_on_a_hard_chain() {
        let base = init_chain_state("testnet".into());
        let parent = "ab".repeat(32);
        let cheap = orphan_child(&base, &parent, CONSENSUS_POW_LIMIT_BITS, true);
        assert!(
            validate_pow_header(&cheap.header).is_ok(),
            "valid PoW at its own bits"
        );
        let state = with_orphan(base, &parent, cheap);
        assert!(parent_has_dependency_evidence_at(
            &state,
            None,
            CONSENSUS_POW_LIMIT_BITS,
            &parent
        ));
        assert!(!parent_has_dependency_evidence_at(
            &state,
            None,
            HARD_EXPECTED_BITS,
            &parent
        ));
    }

    fn orphan_child(state: &ChainState, parent: &str, bits: u32, mined: bool) -> Block {
        let mut header = state
            .dag
            .blocks
            .get(&state.dag.genesis_hash)
            .expect("genesis")
            .header
            .clone();
        header.parents = vec![parent.to_string()];
        header.height = 5;
        header.difficulty = bits;
        header.nonce = 0;
        if mined {
            let (mined, accepted, _, _) = mine_header(header, 10_000_000);
            assert!(accepted, "mine at this difficulty");
            header = mined;
        } else {
            // Find a nonce that does NOT satisfy the target.
            while validate_pow_header(&header).is_ok() {
                header.nonce += 1;
            }
        }
        Block {
            hash: compute_block_hash(&header),
            header,
            transactions: Vec::new(),
        }
    }

    fn with_orphan(mut state: ChainState, parent: &str, child: Block) -> ChainState {
        state
            .orphan_parent_index
            .entry(parent.to_string())
            .or_default()
            .insert(child.hash.clone());
        state.orphan_blocks.insert(child.hash.clone(), child);
        state
    }

    #[test]
    fn activated_v2_evidence_uses_chain_bound_pow_and_header_version() {
        let base = init_chain_state("pulsedag-testnet-v2".into());
        let identity = ProtocolActivationIdentity::activated_v2(
            base.chain_id.clone(),
            base.dag.genesis_hash.clone(),
            pulsedag_core::GHOSTDAG_V1_ORDERING_VERSION,
        );
        let parent = "11".repeat(32);
        let mut header = BlockHeader {
            version: pulsedag_core::BLOCK_HEADER_VERSION_V2,
            parents: vec![parent.clone()],
            timestamp: 1_700_000_000,
            difficulty: CONSENSUS_POW_LIMIT_BITS,
            nonce: 0,
            merkle_root: "33".repeat(32),
            state_root: "44".repeat(32),
            blue_score: 5,
            height: 6,
        };
        while validate_pow_for_protocol(&header, &base, &identity).is_err() {
            header.nonce += 1;
        }
        let v2_child = Block {
            hash: compute_block_hash(&header),
            header,
            transactions: Vec::new(),
        };
        let state = with_orphan(base.clone(), &parent, v2_child);
        assert!(parent_has_dependency_evidence_at(
            &state,
            Some(&identity),
            CONSENSUS_POW_LIMIT_BITS,
            &parent
        ));
        // Same PoW-valid child under another chain id is not evidence.
        let mut other_chain = identity.clone();
        other_chain.chain_id = "pulsedag-private".into();
        assert!(!parent_has_dependency_evidence_at(
            &state,
            Some(&other_chain),
            CONSENSUS_POW_LIMIT_BITS,
            &parent
        ));

        // A legacy v1 child does not satisfy an activated v2 identity.
        let v1_child = orphan_child(&base, &parent, CONSENSUS_POW_LIMIT_BITS, true);
        let state = with_orphan(base, &parent, v1_child);
        assert!(!parent_has_dependency_evidence_at(
            &state,
            Some(&identity),
            CONSENSUS_POW_LIMIT_BITS,
            &parent
        ));
    }

    #[test]
    fn parent_evidence_requires_floor_and_valid_pow_of_a_needing_orphan() {
        let base = init_chain_state("testnet".into());
        let parent = "ab".repeat(32);
        let expected = expected_difficulty(&base);
        assert!(!parent_has_dependency_evidence(&base, None, &parent));

        let valid = orphan_child(&base, &parent, expected, true);
        let state = with_orphan(base.clone(), &parent, valid);
        assert!(parent_has_dependency_evidence(&state, None, &parent));
        // Evidence is per parent: another parent is not backed by it.
        assert!(!parent_has_dependency_evidence(
            &state,
            None,
            &"cd".repeat(32)
        ));

        let invalid = orphan_child(&base, &parent, expected, false);
        let state = with_orphan(base.clone(), &parent, invalid);
        assert!(!parent_has_dependency_evidence(&state, None, &parent));
    }
}

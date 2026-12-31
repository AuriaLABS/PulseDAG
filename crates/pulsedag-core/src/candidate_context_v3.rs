//! Dormant v3 nanosecond candidate context preflight.
//!
//! This composes existing v3 block-envelope, selected-parent retarget,
//! nanosecond timestamp and PulseHash primitives. It does NOT independently
//! derive or authenticate selected-parent/blue-work authority, transaction
//! signatures, UTXO/reward state or protocol activation. Therefore passing
//! this function is never authorization for mined/P2P admission, persistence,
//! or block broadcast. The production daemon startup gate stays fail-closed.

use std::collections::BTreeMap;

use crate::{
    block_envelope_v3::{validate_block_envelope_v3, BlockEnvelopeV3},
    errors::PulseError,
    header_v3::{compute_block_hash_v3, BlockHeaderV3},
    pow_v3::{validate_v3_pow_target, verify_v3_header_pow},
    retarget_context_v3::expected_difficulty_for_selected_parent_v3_ns,
    retarget_v3::validate_candidate_timestamp_v3_ns,
    types::BlockId,
};

/// The result of validating a candidate against a caller-supplied, already
/// consensus-verified ancestry context. This is *not* a block-acceptance token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V3CandidatePreflight {
    pub block_hash: BlockId,
    pub selected_parent: BlockId,
    pub expected_difficulty_bits: u32,
    pub timestamp_ns: u64,
}

fn invalid(message: impl Into<String>) -> PulseError {
    PulseError::InvalidBlock(message.into())
}

/// Check that all independent v3 *header-level* contracts agree for a
/// non-genesis candidate. `headers` and `selected_parents` MUST come from
/// authenticated canonical DAG state, not an untrusted P2P/RPC payload.
///
/// This helper cannot and must not replace state replay, PoW validation of
/// historical parents, selected-parent work authority, protocol identity,
/// contracts-off enforcement or deterministic reward/UTXO acceptance.
pub fn preflight_v3_candidate_context(
    candidate: &BlockEnvelopeV3,
    chain_id: &str,
    selected_parent: &BlockId,
    headers: &BTreeMap<BlockId, BlockHeaderV3>,
    selected_parents: &BTreeMap<BlockId, Option<BlockId>>,
    now_ns: u64,
) -> Result<V3CandidatePreflight, PulseError> {
    validate_block_envelope_v3(candidate, chain_id)?;

    if candidate.header.height == 0 {
        return Err(invalid(
            "v3 genesis requires a separately frozen genesis identity, not candidate preflight",
        ));
    }
    // The dormant v3 pre-nonce builder deliberately sets an all-zero state
    // root. This placeholder is not an authoritative replay commitment:
    // never let an otherwise valid PoW/header make it look admission-ready.
    if candidate.header.state_root == "00".repeat(32) {
        return Err(invalid(
            "v3 candidate state root is unsealed; authoritative replay is required",
        ));
    }
    if !candidate.header.parents.contains(selected_parent) {
        return Err(invalid(
            "v3 selected parent is not listed in candidate header",
        ));
    }

    let mut greatest_parent_height = 0u64;
    let mut newest_parent_timestamp_ns = 0u64;
    for parent in &candidate.header.parents {
        let header = headers
            .get(parent)
            .ok_or_else(|| invalid(format!("v3 candidate missing parent header {parent}")))?;
        let computed = compute_block_hash_v3(header, chain_id)?;
        if computed != *parent {
            return Err(invalid(format!(
                "v3 candidate parent {parent} has a mismatched chain-bound v3 header hash"
            )));
        }
        validate_v3_pow_target(header.difficulty)?;
        // A hash-consistent side parent is not automatically a valid PoW
        // ancestor. Validate ALL direct non-genesis parents, including those
        // outside the selected-parent retarget window.
        if header.height != 0 {
            verify_v3_header_pow(header, chain_id).map_err(|error| {
                invalid(format!(
                    "v3 candidate parent {parent} has invalid historical PoW: {error}"
                ))
            })?;
        }
        greatest_parent_height = greatest_parent_height.max(header.height);
        newest_parent_timestamp_ns = newest_parent_timestamp_ns.max(header.timestamp_ns);
    }
    let expected_height = greatest_parent_height
        .checked_add(1)
        .ok_or_else(|| invalid("v3 candidate height overflow"))?;
    if candidate.header.height != expected_height {
        return Err(invalid(format!(
            "v3 candidate height {} differs from expected {}",
            candidate.header.height, expected_height
        )));
    }

    validate_candidate_timestamp_v3_ns(
        candidate.header.timestamp_ns,
        newest_parent_timestamp_ns,
        now_ns,
    )
    .map_err(|error| invalid(format!("v3 candidate nanosecond timestamp: {error}")))?;

    let retarget = expected_difficulty_for_selected_parent_v3_ns(
        chain_id,
        selected_parent,
        headers,
        selected_parents,
    )
    .map_err(|error| invalid(format!("v3 selected-parent retarget: {error}")))?;
    if candidate.header.difficulty != retarget.expected_bits {
        return Err(invalid(format!(
            "v3 candidate compact difficulty {} differs from expected {}",
            candidate.header.difficulty, retarget.expected_bits
        )));
    }
    verify_v3_header_pow(&candidate.header, chain_id)?;

    Ok(V3CandidatePreflight {
        block_hash: candidate.hash.clone(),
        selected_parent: selected_parent.clone(),
        expected_difficulty_bits: retarget.expected_bits,
        timestamp_ns: candidate.header.timestamp_ns,
    })
}

/// Header-only migration preflight for the locally authenticated matrix/Q64/D=8
/// study. All supplied historical headers and the candidate are checked by the
/// existing bounded GHOSTDAG replay, including every branch's exact target,
/// proof and committed score. No caller-supplied selection or target is trusted.
///
/// Unlike the generic envelope diagnostic above, this does not
/// assume a v2 transaction body. The caller must still check hybrid witness
/// commitments, authorization, GD-08 state, accepted membership and activation.
/// This is intentionally not an admission capability.
#[cfg(feature = "pulsehash-study")]
pub fn preflight_authenticated_pulsehash_d8_candidate(
    startup: &crate::pulsehash_startup_study::AuthenticatedD8Startup<'_>,
    genesis_header: &BlockHeaderV3,
    history: &[BlockHeaderV3],
    candidate: &BlockHeaderV3,
    candidate_hash: &str,
    now_ns: u64,
) -> Result<V3CandidatePreflight, PulseError> {
    use crate::{
        native_ghostdag_policy_candidate_v3::derive_pulsehash_d8_ghostdag_study,
        native_parent_dag_context_v3::MAX_DORMANT_V3_DAG_HEADERS,
        pow_v3::pulsehash_cpu_study::CpuProfile,
    };

    let binding = startup.binding();
    let chain = binding.chain_id();
    let genesis = hex::encode(binding.genesis_hash());
    // The bounded replay chooses the difficulty rule by chain.
    if startup.counts_blue_blocks() != (chain == crate::pow_v3::K32_SETTLEMENT_CHAIN) {
        return Err(invalid("PulseHash D=8 work rules of another study"));
    }
    // Reserve room for the canonical root and the candidate before copying
    // any supplied history. The shared replay enforces tighter profile caps.
    if history.len() >= MAX_DORMANT_V3_DAG_HEADERS - 1 {
        return Err(invalid(
            "PulseHash D=8 candidate history exceeds local budget",
        ));
    }
    if compute_block_hash_v3(genesis_header, chain)? != genesis {
        return Err(invalid(
            "PulseHash D=8 candidate genesis differs from local pin",
        ));
    }
    if candidate.height == 0 || candidate.state_root == "00".repeat(32) {
        return Err(invalid(
            "PulseHash D=8 requires a sealed non-genesis candidate",
        ));
    }
    if compute_block_hash_v3(candidate, chain)? != candidate_hash {
        return Err(invalid("PulseHash D=8 candidate hash mismatch"));
    }

    // Hashing checks bounded header shape before we clone it. Reject a
    // candidate already present in prior history or used as its ancestor.
    let mut timestamps = BTreeMap::from([(genesis.clone(), genesis_header.timestamp_ns)]);
    for header in history {
        let hash = compute_block_hash_v3(header, chain)?;
        if hash == candidate_hash
            || header.parents.iter().any(|parent| parent == candidate_hash)
            || timestamps.insert(hash, header.timestamp_ns).is_some()
        {
            return Err(invalid(
                "PulseHash D=8 candidate history is not distinct prior history",
            ));
        }
    }
    let mut newest_parent = 0;
    for parent in &candidate.parents {
        let timestamp = timestamps
            .get(parent)
            .ok_or_else(|| invalid("PulseHash D=8 candidate missing parent"))?;
        newest_parent = newest_parent.max(*timestamp);
    }
    validate_candidate_timestamp_v3_ns(candidate.timestamp_ns, newest_parent, now_ns)
        .map_err(|error| invalid(format!("PulseHash D=8 candidate timestamp: {error}")))?;

    let profile = CpuProfile::new(chain)?;
    let mut complete = history.to_vec();
    complete.push(candidate.clone());
    let replay = derive_pulsehash_d8_ghostdag_study(&profile, &genesis, genesis_header, &complete)?;
    let selected_parent = replay
        .blocks
        .get(candidate_hash)
        .and_then(|metadata| metadata.selected_parent.clone())
        .ok_or_else(|| invalid("PulseHash D=8 replay did not derive candidate selection"))?;

    Ok(V3CandidatePreflight {
        block_hash: candidate_hash.to_owned(),
        selected_parent,
        // The shared replay has independently derived and compared these bits
        // for every non-genesis block, including this candidate.
        expected_difficulty_bits: candidate.difficulty,
        timestamp_ns: candidate.timestamp_ns,
    })
}

/// Derive an unmined header's selection and target under the authenticated
/// D=8 study identity. The result is metadata only, not a mining job or proof
/// of accepted monetary state. Public consensus parameters remain unfrozen.
#[cfg(feature = "pulsehash-study")]
pub fn preview_authenticated_pulsehash_d8_template(
    startup: &crate::pulsehash_startup_study::AuthenticatedD8Startup<'_>,
    genesis_header: &BlockHeaderV3,
    history: &[BlockHeaderV3],
    candidate: &BlockHeaderV3,
    now_ns: u64,
) -> Result<crate::native_ghostdag_policy_candidate_v3::PulseHashD8TemplateStudy, PulseError> {
    use crate::{
        native_ghostdag_policy_candidate_v3::preview_pulsehash_d8_template_study,
        native_parent_dag_context_v3::MAX_DORMANT_V3_DAG_HEADERS,
        pow_v3::pulsehash_cpu_study::CpuProfile,
    };

    let binding = startup.binding();
    let chain = binding.chain_id();
    let genesis = hex::encode(binding.genesis_hash());
    // The bounded replay chooses the difficulty rule by chain.
    if startup.counts_blue_blocks() != (chain == crate::pow_v3::K32_SETTLEMENT_CHAIN) {
        return Err(invalid("PulseHash D=8 work rules of another study"));
    }
    if history.len() >= MAX_DORMANT_V3_DAG_HEADERS - 1 {
        return Err(invalid(
            "PulseHash D=8 template history exceeds local budget",
        ));
    }
    if compute_block_hash_v3(genesis_header, chain)? != genesis {
        return Err(invalid(
            "PulseHash D=8 template genesis differs from local pin",
        ));
    }
    crate::header_v3::validate_block_header_v3_shape(candidate, chain)?;
    if candidate.height == 0 || candidate.nonce != 0 || candidate.state_root != "00".repeat(32) {
        return Err(invalid(
            "PulseHash D=8 requires an unsealed nonce-free template",
        ));
    }
    let mut timestamps = BTreeMap::from([(genesis.clone(), genesis_header.timestamp_ns)]);
    for header in history {
        let hash = compute_block_hash_v3(header, chain)?;
        if timestamps.insert(hash, header.timestamp_ns).is_some() {
            return Err(invalid("PulseHash D=8 template history is not distinct"));
        }
    }
    let mut newest_parent = 0;
    for parent in &candidate.parents {
        let timestamp = timestamps
            .get(parent)
            .ok_or_else(|| invalid("PulseHash D=8 template missing parent"))?;
        newest_parent = newest_parent.max(*timestamp);
    }
    validate_candidate_timestamp_v3_ns(candidate.timestamp_ns, newest_parent, now_ns)
        .map_err(|error| invalid(format!("PulseHash D=8 template timestamp: {error}")))?;

    let profile = CpuProfile::new(chain)?;
    preview_pulsehash_d8_template_study(&profile, &genesis, genesis_header, history, candidate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        block_envelope_v3::build_block_envelope_v3, pow_v3::evaluate_v3_header_pow,
        protocol::BLOCK_HEADER_VERSION_V3, types::compute_merkle_root,
    };

    const CHAIN: &str = "pulsedag-v3-context-candidate";
    const BASE_NS: u64 = 1_800_000_000_000_000_000;
    const TARGET_BITS: u32 = 0x207f_ffff;

    fn header(height: u64, parents: Vec<BlockId>, timestamp_ns: u64) -> BlockHeaderV3 {
        BlockHeaderV3 {
            version: BLOCK_HEADER_VERSION_V3,
            parents,
            timestamp_ns,
            difficulty: TARGET_BITS,
            nonce: 0,
            merkle_root: compute_merkle_root(&[]),
            state_root: "33".repeat(32),
            blue_score: height,
            height,
        }
    }

    type History = (
        BTreeMap<BlockId, BlockHeaderV3>,
        BTreeMap<BlockId, Option<BlockId>>,
        BlockId,
    );

    fn single_genesis() -> History {
        let genesis = header(0, vec![], BASE_NS);
        let hash = compute_block_hash_v3(&genesis, CHAIN).unwrap();
        let mut headers = BTreeMap::new();
        headers.insert(hash.clone(), genesis);
        let mut selected = BTreeMap::new();
        selected.insert(hash.clone(), None);
        (headers, selected, hash)
    }

    fn mine_candidate(parent: &str, timestamp_ns: u64) -> BlockEnvelopeV3 {
        let mut candidate = header(1, vec![parent.to_string()], timestamp_ns);
        for nonce in 0..512 {
            candidate.nonce = nonce;
            let pow = evaluate_v3_header_pow(&candidate, CHAIN).unwrap();
            if pow.pow.accepted {
                return build_block_envelope_v3(CHAIN, candidate, vec![]).unwrap();
            }
        }
        panic!("test fixture could not find a valid easy-target nonce");
    }

    #[test]
    fn valid_five_hundred_ms_candidate_agrees_on_all_header_rules() {
        let (headers, selected, genesis) = single_genesis();
        let candidate = mine_candidate(&genesis, BASE_NS + 500_000_000);
        let result = preflight_v3_candidate_context(
            &candidate,
            CHAIN,
            &genesis,
            &headers,
            &selected,
            BASE_NS + 500_000_000,
        )
        .unwrap();
        assert_eq!(result.block_hash, candidate.hash);
        assert_eq!(result.selected_parent, genesis);
        assert_eq!(result.expected_difficulty_bits, TARGET_BITS);
        assert_eq!(result.timestamp_ns, BASE_NS + 500_000_000);
    }

    #[test]
    fn wrong_chain_and_selected_parent_or_missing_history_fail() {
        let (mut headers, selected, genesis) = single_genesis();
        let candidate = mine_candidate(&genesis, BASE_NS + 500_000_000);
        assert!(preflight_v3_candidate_context(
            &candidate,
            "another-network",
            &genesis,
            &headers,
            &selected,
            BASE_NS,
        )
        .is_err());
        assert!(preflight_v3_candidate_context(
            &candidate,
            CHAIN,
            &"ff".repeat(32),
            &headers,
            &selected,
            BASE_NS,
        )
        .is_err());
        headers.remove(&genesis);
        assert!(preflight_v3_candidate_context(
            &candidate, CHAIN, &genesis, &headers, &selected, BASE_NS,
        )
        .is_err());
    }

    #[test]
    fn parent_hash_height_and_nanosecond_order_fail_closed() {
        let (mut headers, selected, genesis) = single_genesis();
        let candidate = mine_candidate(&genesis, BASE_NS + 500_000_000);
        headers.get_mut(&genesis).unwrap().nonce += 1;
        assert!(preflight_v3_candidate_context(
            &candidate, CHAIN, &genesis, &headers, &selected, BASE_NS,
        )
        .is_err());

        let (headers, selected, genesis) = single_genesis();
        let mut wrong_height = candidate.clone();
        wrong_height.header.height = 2;
        wrong_height.hash = compute_block_hash_v3(&wrong_height.header, CHAIN).unwrap();
        assert!(preflight_v3_candidate_context(
            &wrong_height,
            CHAIN,
            &genesis,
            &headers,
            &selected,
            BASE_NS,
        )
        .is_err());

        let mut stale = candidate.clone();
        stale.header.timestamp_ns = BASE_NS;
        stale.hash = compute_block_hash_v3(&stale.header, CHAIN).unwrap();
        assert!(preflight_v3_candidate_context(
            &stale, CHAIN, &genesis, &headers, &selected, BASE_NS,
        )
        .is_err());

        let mut future = candidate;
        future.header.timestamp_ns = BASE_NS + 2_000_000_000;
        future.hash = compute_block_hash_v3(&future.header, CHAIN).unwrap();
        assert!(preflight_v3_candidate_context(
            &future, CHAIN, &genesis, &headers, &selected, BASE_NS,
        )
        .is_err());
    }

    #[test]
    fn difficulty_and_pow_are_checked_after_linkage() {
        let (headers, selected, genesis) = single_genesis();
        let mut candidate = mine_candidate(&genesis, BASE_NS + 500_000_000);
        candidate.header.difficulty = 0x1e0f_ffff;
        candidate.hash = compute_block_hash_v3(&candidate.header, CHAIN).unwrap();
        assert!(preflight_v3_candidate_context(
            &candidate, CHAIN, &genesis, &headers, &selected, BASE_NS,
        )
        .is_err());

        candidate.header.difficulty = TARGET_BITS;
        let mut found_rejected = false;
        for nonce in 0..64 {
            candidate.header.nonce = nonce;
            let proof = evaluate_v3_header_pow(&candidate.header, CHAIN).unwrap();
            if !proof.pow.accepted {
                candidate.hash = compute_block_hash_v3(&candidate.header, CHAIN).unwrap();
                found_rejected = true;
                break;
            }
        }
        assert!(found_rejected);
        assert!(preflight_v3_candidate_context(
            &candidate, CHAIN, &genesis, &headers, &selected, BASE_NS,
        )
        .is_err());
    }

    #[test]
    fn non_selected_parent_with_valid_hash_but_invalid_pow_is_rejected() {
        let (mut headers, mut selected, genesis) = single_genesis();
        let mut side = header(1, vec![genesis.clone()], BASE_NS + 250_000_000);
        let bad_nonce = (0..512_u64)
            .find(|nonce| {
                side.nonce = *nonce;
                !evaluate_v3_header_pow(&side, CHAIN).unwrap().pow.accepted
            })
            .expect("easy-target side parent must have a rejected nonce");
        side.nonce = bad_nonce;
        let side_hash = compute_block_hash_v3(&side, CHAIN).unwrap();
        headers.insert(side_hash.clone(), side);
        selected.insert(side_hash.clone(), Some(genesis.clone()));

        let mut parents = vec![genesis.clone(), side_hash];
        parents.sort();
        let mut header = header(2, parents, BASE_NS + 500_000_000);
        let good_nonce = (0..512_u64)
            .find(|nonce| {
                header.nonce = *nonce;
                evaluate_v3_header_pow(&header, CHAIN).unwrap().pow.accepted
            })
            .expect("v3 candidate itself must have a valid PoW nonce");
        header.nonce = good_nonce;
        let candidate = build_block_envelope_v3(CHAIN, header, vec![]).unwrap();

        let error = preflight_v3_candidate_context(
            &candidate,
            CHAIN,
            &genesis,
            &headers,
            &selected,
            BASE_NS + 500_000_000,
        )
        .unwrap_err();
        assert!(error.to_string().contains("invalid historical PoW"));
    }

    #[test]
    fn dormant_zero_state_root_is_rejected_even_with_valid_v3_pow() {
        let (headers, selected, genesis) = single_genesis();
        let mut candidate = mine_candidate(&genesis, BASE_NS + 500_000_000);
        candidate.header.state_root = "00".repeat(32);
        let mut found_pow = false;
        for nonce in 0..512 {
            candidate.header.nonce = nonce;
            let evaluation = evaluate_v3_header_pow(&candidate.header, CHAIN).unwrap();
            if evaluation.pow.accepted {
                candidate.hash = evaluation.block_hash;
                found_pow = true;
                break;
            }
        }
        assert!(
            found_pow,
            "fixture must reach a valid PoW despite the placeholder"
        );
        let error = preflight_v3_candidate_context(
            &candidate,
            CHAIN,
            &genesis,
            &headers,
            &selected,
            BASE_NS + 500_000_000,
        )
        .unwrap_err();
        assert!(error.to_string().contains("state root is unsealed"));
        // This guard does not reject a correctly sealed ordinary candidate.
        let sealed = mine_candidate(&genesis, BASE_NS + 500_000_000);
        assert!(preflight_v3_candidate_context(
            &sealed,
            CHAIN,
            &genesis,
            &headers,
            &selected,
            BASE_NS + 500_000_000,
        )
        .is_ok());
    }

    #[test]
    fn dormant_pre_nonce_handoff_requires_state_root_change_and_fresh_v3_pow() {
        use crate::pre_nonce_template_v3::build_dormant_v3_pre_nonce_template;

        let (headers, selected, genesis) = single_genesis();
        let timestamp_ns = BASE_NS + 500_000_000;
        let dormant = build_dormant_v3_pre_nonce_template(
            CHAIN,
            vec![genesis.clone()],
            &genesis,
            &headers,
            &selected,
            timestamp_ns,
            timestamp_ns,
            1,
            vec![],
        )
        .unwrap();

        assert!(!dormant.ready_for_nonce_search());
        assert_eq!(dormant.envelope().header.timestamp_ns, timestamp_ns);
        assert_eq!(dormant.envelope().header.difficulty, TARGET_BITS);
        assert_eq!(dormant.envelope().header.state_root, "00".repeat(32));

        // Even a real v3 PoW nonce cannot turn an unsealed pre-state
        // template into a candidate eligible for the dormant preflight.
        let mut unsealed_header = dormant.envelope().header.clone();
        let mut unsealed_pow_found = false;
        for nonce in 0..512 {
            unsealed_header.nonce = nonce;
            if evaluate_v3_header_pow(&unsealed_header, CHAIN)
                .unwrap()
                .pow
                .accepted
            {
                unsealed_pow_found = true;
                break;
            }
        }
        assert!(unsealed_pow_found, "unsealed PoW fixture must be mineable");
        let unsealed = build_block_envelope_v3(CHAIN, unsealed_header, vec![]).unwrap();
        let error = preflight_v3_candidate_context(
            &unsealed,
            CHAIN,
            &genesis,
            &headers,
            &selected,
            timestamp_ns,
        )
        .unwrap_err();
        assert!(error.to_string().contains("state root is unsealed"));

        // Changing the committed root invalidates the original envelope
        // identity; a new root requires its own correctly bound hash/PoW.
        // This test root is NOT an authoritative state replay proof.
        let mut tampered = unsealed.clone();
        tampered.header.state_root = "44".repeat(32);
        let tampered_error = preflight_v3_candidate_context(
            &tampered,
            CHAIN,
            &genesis,
            &headers,
            &selected,
            timestamp_ns,
        )
        .unwrap_err();
        assert!(
            tampered_error
                .to_string()
                .contains("v3 envelope hash does not match chain-bound v3 header"),
            "root mutation must fail at the envelope hash gate, not a later PoW check"
        );

        let mut sealed_header = tampered.header;
        let mut sealed_pow_found = false;
        for nonce in 0..512 {
            sealed_header.nonce = nonce;
            if evaluate_v3_header_pow(&sealed_header, CHAIN)
                .unwrap()
                .pow
                .accepted
            {
                sealed_pow_found = true;
                break;
            }
        }
        assert!(
            sealed_pow_found,
            "changed-root PoW fixture must be mineable"
        );
        let sealed = build_block_envelope_v3(CHAIN, sealed_header, vec![]).unwrap();
        assert_ne!(unsealed.hash, sealed.hash);
        let checked = preflight_v3_candidate_context(
            &sealed,
            CHAIN,
            &genesis,
            &headers,
            &selected,
            timestamp_ns,
        )
        .unwrap();
        assert_eq!(checked.block_hash, sealed.hash);
        assert_eq!(checked.timestamp_ns, timestamp_ns);
        assert_eq!(checked.expected_difficulty_bits, TARGET_BITS);
        assert!(!dormant.ready_for_nonce_search());
    }

    #[test]
    fn genesis_is_outside_candidate_acceptance_preflight() {
        let (headers, selected, genesis) = single_genesis();
        let genesis_candidate =
            build_block_envelope_v3(CHAIN, headers[&genesis].clone(), vec![]).unwrap();
        assert!(preflight_v3_candidate_context(
            &genesis_candidate,
            CHAIN,
            &genesis,
            &headers,
            &selected,
            BASE_NS,
        )
        .is_err());
    }
}

#[cfg(all(test, feature = "pulsehash-study"))]
mod authenticated_d8_candidate_tests {
    use super::*;
    use crate::{
        genesis_v3::dormant_native_genesis_envelope_v3_ns,
        hybrid_authorization::sign_hybrid,
        ml_dsa_65,
        pow::{canonical_pow_engine, PowEngine},
        pow_v3::{pulsehash_cpu_study::CpuProfile, v3_pow_preimage_bytes},
        pulsehash_startup_study::{AuthenticatedD8Startup, D8StartupPin},
        ChainBindingV3,
    };
    use ed25519_dalek::SigningKey;

    const TIME: u64 = 1_800_000_000_000_000_001;
    const INITIAL: u32 = 0x207f_ffff;
    const D8: u32 = 0x2071_c778;

    fn fixture() -> (D8StartupPin, BlockHeaderV3, BlockId) {
        fixture_with_config(3)
    }

    fn fixture_with_config(config: u8) -> (D8StartupPin, BlockHeaderV3, BlockId) {
        let chain = "ac".repeat(32);
        let genesis = dormant_native_genesis_envelope_v3_ns(&chain, TIME).unwrap();
        let digest = |hex: &str| hex::decode(hex).unwrap().try_into().unwrap();
        let binding = ChainBindingV3::new(chain, digest(&genesis.hash)).unwrap();
        let pin = D8StartupPin::new(
            binding,
            digest("70347c83b67766b02625b5d289c86b4b654600e40d6f2d925cc3f94eab150783"),
            digest("aefa0aba21c331ddaa00269f771c4de68d7a646a5543f069f641a5785101eab6"),
            [config; 32],
            TIME,
        )
        .unwrap();
        (pin, genesis.header, genesis.hash)
    }

    fn authenticate(pin: &D8StartupPin) -> AuthenticatedD8Startup<'_> {
        let seed = [73; 32];
        let ed = SigningKey::from_bytes(&seed).verifying_key().to_bytes();
        let (pq, secret) = ml_dsa_65::keygen_from_seed(&[89; 32]);
        let signature = sign_hybrid(&seed, &secret, pin.payload()).unwrap();
        pin.authenticate(pin.payload(), &ed, &pq, &signature)
            .unwrap()
    }

    fn child(
        genesis: &BlockHeaderV3,
        parents: Vec<BlockId>,
        time: u64,
        height: u64,
        score: u64,
        bits: u32,
    ) -> BlockHeaderV3 {
        BlockHeaderV3 {
            parents,
            timestamp_ns: time,
            height,
            blue_score: score,
            difficulty: bits,
            nonce: 0,
            merkle_root: "22".repeat(32),
            state_root: "33".repeat(32),
            ..genesis.clone()
        }
    }

    fn mine(profile: &CpuProfile, mut header: BlockHeaderV3) -> BlockHeaderV3 {
        let nonce = {
            let job = profile.prepare(&header, header.difficulty).unwrap();
            (0..512).find(|nonce| job.meets_target(*nonce)).unwrap()
        };
        header.nonce = nonce;
        header
    }

    #[test]
    fn d8_handoff_rejects_another_valid_solution_and_pin() {
        use crate::pre_nonce_template_v3::D8HeaderTemplate;

        let (pin, genesis, root) = fixture();
        let startup = authenticate(&pin);
        let chain = startup.binding().chain_id();
        let profile = CpuProfile::new(chain).unwrap();
        let now = TIME + 250_000_000;
        let mut draft = child(&genesis, vec![root.clone()], now, 1, 0, 0);
        draft.state_root = "00".repeat(32);
        let prepare = |h| D8HeaderTemplate::prepare(&startup, &genesis, &[], h, now);
        let job = prepare(draft.clone()).unwrap();
        assert_eq!(job.selected_parent(), &root);
        assert_eq!(job.header().difficulty, INITIAL);
        assert_eq!(job.header().blue_score, 1);
        draft.difficulty = INITIAL;
        assert!(prepare(draft.clone()).is_err());
        draft.difficulty = 0;
        draft.blue_score = 1;
        assert!(prepare(draft).is_err());

        let mut sealed = job.header().clone();
        sealed.state_root = "33".repeat(32);
        let solved = mine(&profile, sealed.clone());
        let hash = compute_block_hash_v3(&solved, chain).unwrap();
        let check =
            |h: &BlockHeaderV3, id: &str| job.check_solution(&startup, &genesis, &[], h, id, now);
        assert!(check(&solved, &hash).is_ok());
        assert!(check(&solved, &root).is_err());
        let unsealed = job.header();
        let id = compute_block_hash_v3(unsealed, chain).unwrap();
        assert!(check(unsealed, &id).is_err());
        let (other_pin, _, _) = fixture_with_config(4);
        let other = authenticate(&other_pin);
        assert!(job
            .check_solution(&other, &genesis, &[], &solved, &hash, now)
            .is_err());

        sealed.merkle_root = "44".repeat(32);
        let swapped = mine(&profile, sealed);
        let id = compute_block_hash_v3(&swapped, chain).unwrap();
        let verify = preflight_authenticated_pulsehash_d8_candidate;
        assert!(verify(&startup, &genesis, &[], &swapped, &id, now).is_ok());
        assert!(check(&swapped, &id).is_err());
    }

    #[test]
    fn d8_authenticated_template_bootstrap_and_mined_preflight_agree() {
        let (pin, genesis, root) = fixture();
        let startup = authenticate(&pin);
        let chain = startup.binding().chain_id();
        let profile = CpuProfile::new(chain).unwrap();
        let mut first = child(&genesis, vec![root.clone()], TIME + 250_000_000, 1, 0, 0);
        first.state_root = "00".repeat(32);
        let preview = preview_authenticated_pulsehash_d8_template(
            &startup,
            &genesis,
            &[],
            &first,
            first.timestamp_ns,
        )
        .unwrap();
        assert_eq!(preview.selected_parent, root);
        assert_eq!(preview.blue_score, 1);
        assert_eq!(preview.expected_bits, INITIAL);
        first.blue_score = preview.blue_score;
        first.difficulty = preview.expected_bits;
        first.state_root = "33".repeat(32);
        let first = mine(&profile, first);
        let first_id = compute_block_hash_v3(&first, chain).unwrap();
        assert!(preflight_authenticated_pulsehash_d8_candidate(
            &startup,
            &genesis,
            &[],
            &first,
            &first_id,
            first.timestamp_ns,
        )
        .is_ok());

        let mut right = first.clone();
        right.merkle_root = "44".repeat(32);
        let right = mine(&profile, right);
        let right_id = compute_block_hash_v3(&right, chain).unwrap();
        let mut parents = vec![first_id, right_id];
        parents.sort();
        let mut merged = child(&genesis, parents, TIME + 500_000_000, 2, 0, 0);
        merged.state_root = "00".repeat(32);
        let a = preview_authenticated_pulsehash_d8_template(
            &startup,
            &genesis,
            &[first.clone(), right.clone()],
            &merged,
            merged.timestamp_ns,
        )
        .unwrap();
        let b = preview_authenticated_pulsehash_d8_template(
            &startup,
            &genesis,
            &[right.clone(), first.clone()],
            &merged,
            merged.timestamp_ns,
        )
        .unwrap();
        assert_eq!(a.selected_parent, b.selected_parent);
        assert_eq!(a.blue_score, b.blue_score);
        assert_eq!(a.expected_bits, b.expected_bits);
        assert_eq!(a.blue_score, 3);
        assert_eq!(a.expected_bits, D8);
        let prepare = crate::pre_nonce_template_v3::D8HeaderTemplate::prepare;
        let prior = [first.clone(), right.clone()];
        let now = merged.timestamp_ns;
        let job = prepare(&startup, &genesis, &prior, merged.clone(), now).unwrap();
        merged.blue_score = a.blue_score;
        merged.difficulty = a.expected_bits;
        merged.state_root = "33".repeat(32);
        let merged = mine(&profile, merged);
        let hash = compute_block_hash_v3(&merged, chain).unwrap();
        let submit = |history: &[BlockHeaderV3]| {
            job.check_solution(&startup, &genesis, history, &merged, &hash, now)
        };
        assert!(submit(&prior[..1]).is_err());
        assert!(submit(&prior[1..]).is_err());
        assert!(submit(&[right.clone(), first.clone()]).is_ok());
        let checked = preflight_authenticated_pulsehash_d8_candidate(
            &startup,
            &genesis,
            &[first, right],
            &merged,
            &hash,
            merged.timestamp_ns,
        )
        .unwrap();
        assert_eq!(checked.selected_parent, a.selected_parent);
        assert_eq!(checked.expected_difficulty_bits, a.expected_bits);
    }

    #[test]
    fn d8_authenticated_template_rejects_foreign_or_unavailable_context() {
        let (pin, genesis, root) = fixture();
        let startup = authenticate(&pin);
        let mut first = child(&genesis, vec![root], TIME + 500_000_000, 1, 0, 0);
        first.state_root = "00".repeat(32);
        let mut foreign = genesis.clone();
        foreign.timestamp_ns += 1;
        assert!(preview_authenticated_pulsehash_d8_template(
            &startup,
            &foreign,
            &[],
            &first,
            first.timestamp_ns,
        )
        .is_err());
        assert!(preview_authenticated_pulsehash_d8_template(
            &startup,
            &genesis,
            &[],
            &first,
            first.timestamp_ns - 1_000_000_001,
        )
        .is_err());
        let mut wrong = first.clone();
        wrong.parents = vec!["ff".repeat(32)];
        assert!(preview_authenticated_pulsehash_d8_template(
            &startup,
            &genesis,
            &[],
            &wrong,
            wrong.timestamp_ns,
        )
        .is_err());
        first.nonce = 1;
        assert!(preview_authenticated_pulsehash_d8_template(
            &startup,
            &genesis,
            &[],
            &first,
            first.timestamp_ns,
        )
        .is_err());
    }

    #[test]
    fn d8_first_child_and_multiparent_arrival_are_deterministic() {
        let (pin, genesis, root) = fixture();
        let startup = authenticate(&pin);
        let chain = startup.binding().chain_id();
        let profile = CpuProfile::new(chain).unwrap();
        let left = mine(
            &profile,
            child(
                &genesis,
                vec![root.clone()],
                TIME + 250_000_000,
                1,
                1,
                INITIAL,
            ),
        );
        let left_id = compute_block_hash_v3(&left, chain).unwrap();
        let first = preflight_authenticated_pulsehash_d8_candidate(
            &startup,
            &genesis,
            &[],
            &left,
            &left_id,
            left.timestamp_ns,
        )
        .unwrap();
        assert_eq!(first.selected_parent, root);
        assert_eq!(first.expected_difficulty_bits, INITIAL);

        let mut right = left.clone();
        right.merkle_root = "44".repeat(32);
        let right = mine(&profile, right);
        let right_id = compute_block_hash_v3(&right, chain).unwrap();
        let mut parents = vec![left_id, right_id];
        parents.sort();
        let merged = mine(
            &profile,
            child(&genesis, parents.clone(), TIME + 500_000_000, 2, 3, D8),
        );
        let merged_id = compute_block_hash_v3(&merged, chain).unwrap();
        let verify = |history: &[BlockHeaderV3]| {
            preflight_authenticated_pulsehash_d8_candidate(
                &startup,
                &genesis,
                history,
                &merged,
                &merged_id,
                merged.timestamp_ns,
            )
            .unwrap()
        };
        let a = verify(&[left.clone(), right.clone()]);
        let b = verify(&[right, left]);
        assert_eq!(a, b);
        assert!(parents.contains(&a.selected_parent));
        assert_eq!(a.expected_difficulty_bits, D8);
    }

    #[test]
    fn d8_rejects_legacy_only_work_and_forged_target_score_or_context() {
        let (pin, genesis, root) = fixture();
        let startup = authenticate(&pin);
        let chain = startup.binding().chain_id();
        let profile = CpuProfile::new(chain).unwrap();
        let first = mine(
            &profile,
            child(&genesis, vec![root], TIME + 250_000_000, 1, 1, INITIAL),
        );
        let first_id = compute_block_hash_v3(&first, chain).unwrap();
        let next = child(&genesis, vec![first_id], TIME + 500_000_000, 2, 2, D8);
        let good = mine(&profile, next.clone());
        let verify = |history: &[BlockHeaderV3], header: &BlockHeaderV3| {
            let hash = compute_block_hash_v3(header, chain).unwrap();
            preflight_authenticated_pulsehash_d8_candidate(
                &startup,
                &genesis,
                history,
                header,
                &hash,
                header.timestamp_ns,
            )
        };
        assert!(verify(std::slice::from_ref(&first), &good).is_ok());
        assert!(verify(&[], &good).is_err());
        assert!(verify(&[first.clone(), good.clone()], &good).is_err());

        let mut d2 = next.clone();
        d2.difficulty = 0x2066_6665;
        let d2 = mine(&profile, d2);
        assert!(verify(std::slice::from_ref(&first), &d2).is_err());

        let mut score = next.clone();
        score.blue_score += 1;
        let score = mine(&profile, score);
        assert!(verify(std::slice::from_ref(&first), &score).is_err());

        let mut old = next;
        let nonce = (0..512)
            .find(|nonce| {
                old.nonce = *nonce;
                canonical_pow_engine()
                    .evaluate_pre_pow_bytes_with_nonce(
                        &v3_pow_preimage_bytes(&old, chain).unwrap(),
                        *nonce,
                        old.difficulty,
                    )
                    .accepted
                    && !profile.evaluate_header(&old, D8).unwrap().accepted
            })
            .unwrap();
        old.nonce = nonce;
        assert!(verify(std::slice::from_ref(&first), &old).is_err());

        // A separate PoW-valid block with an invalid committed blue score
        // must not be trusted merely because it is off the selected spine.
        assert!(verify(&[first, score], &mine(&profile, old)).is_err());
    }

    #[test]
    fn d8_rejects_wrong_genesis_hash_clock_unsealed_and_oversized_history() {
        let (pin, genesis, root) = fixture();
        let startup = authenticate(&pin);
        let chain = startup.binding().chain_id();
        let profile = CpuProfile::new(chain).unwrap();
        let first = mine(
            &profile,
            child(&genesis, vec![root], TIME + 500_000_000, 1, 1, INITIAL),
        );
        let hash = compute_block_hash_v3(&first, chain).unwrap();
        let verify = |root: &BlockHeaderV3,
                      history: &[BlockHeaderV3],
                      header: &BlockHeaderV3,
                      hash: &str,
                      now| {
            preflight_authenticated_pulsehash_d8_candidate(
                &startup, root, history, header, hash, now,
            )
        };
        assert!(verify(&genesis, &[], &first, &hash, first.timestamp_ns).is_ok());
        let mut wrong_root = genesis.clone();
        wrong_root.timestamp_ns += 1;
        assert!(verify(&wrong_root, &[], &first, &hash, first.timestamp_ns).is_err());
        assert!(verify(&genesis, &[], &first, &"ff".repeat(32), first.timestamp_ns).is_err());
        assert!(verify(
            &genesis,
            &[],
            &first,
            &hash,
            first.timestamp_ns - 1_000_000_001,
        )
        .is_err());
        let mut unsealed = first.clone();
        unsealed.state_root = "00".repeat(32);
        let unsealed = mine(&profile, unsealed);
        let unsealed_hash = compute_block_hash_v3(&unsealed, chain).unwrap();
        assert!(verify(
            &genesis,
            &[],
            &unsealed,
            &unsealed_hash,
            unsealed.timestamp_ns,
        )
        .is_err());
        let oversized = vec![first.clone(); 128];
        assert!(verify(&genesis, &oversized, &first, &hash, first.timestamp_ns).is_err());
    }
}

//! Drive the nine generic header checks with KHeavyHash-only and PulseHash work.
//! No network transport, state admission or production writer is involved.

use super::{BlockEnvelopeV3, BlockHeaderV3, CpuProfile, Value};
use pulsedag_core::{
    block_envelope_v3::{
        build_block_envelope_v3, validate_dormant_native_v3_monetary_body_preflight,
    },
    candidate_context_v3::preflight_v3_candidate_context,
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    native_parent_dag_context_v3::verify_dormant_native_v3_parent_dag,
    pow::{canonical_pow_engine, PowEngine},
    pow_v3::v3_pow_preimage_bytes,
    pre_nonce_template_v3::build_dormant_v3_pre_nonce_template,
    protocol::BLOCK_HEADER_VERSION_V3,
    retarget_context_v3::selected_parent_retarget_window_v3_ns,
    reward_settlement_v3::build_reward_claim_transaction_v3,
    types::compute_merkle_root,
};
use pulsedag_p2p::messages::{
    direct_getblock_v1::{
        DirectGetBlockRequestV1, DirectGetBlockWireError, DIRECT_GETBLOCK_PROTOCOL_V1,
    },
    native_v3_getblock_candidate_v1::{
        decode_native_v3_getblock_candidate_response, NativeV3GetBlockCandidateResponse,
        NATIVE_V3_GETBLOCK_CANDIDATE_VERSION,
    },
    native_v3_sync_recovery_v1::{NativeV3SyncError, NativeV3SyncRecovery},
};
use pulsedag_storage::{NativeV3EnvelopeRestoreRecordV1, NativeV3HeaderRestoreRecordV2};
use std::{collections::BTreeMap, time::Instant};

const START: u64 = 1_800_000_000_000_000_001;
const TICK: u64 = 500_000_000;

#[derive(Clone, Copy, PartialEq)]
enum Work {
    KHeavyHashOnly,
    PulseHash,
}

// Use a historical reward body to reach the proof check in the historical
// validator. A hybrid claim might be rejected before the proof is examined.
fn block(chain: &str, parent: &str, height: u64, work: Work) -> BlockEnvelopeV3 {
    let txs = vec![build_reward_claim_transaction_v3("pulse1native-miner", height, chain).unwrap()];
    let mut h = BlockHeaderV3 {
        version: BLOCK_HEADER_VERSION_V3,
        parents: vec![parent.into()],
        timestamp_ns: START + height * TICK,
        difficulty: 0x207f_ffff,
        nonce: 0,
        merkle_root: compute_merkle_root(&txs),
        state_root: "33".repeat(32),
        blue_score: height,
        height,
    };
    let seed = v3_pow_preimage_bytes(&h, chain).unwrap();
    let profile = CpuProfile::new(chain).unwrap();
    for nonce in 0..256 {
        h.nonce = nonce;
        let selected = profile.evaluate_header(&h, h.difficulty).unwrap().accepted;
        let old = canonical_pow_engine()
            .evaluate_pre_pow_bytes_with_nonce(&seed, nonce, h.difficulty)
            .accepted;
        if match work {
            Work::KHeavyHashOnly => old && !selected,
            Work::PulseHash => selected,
        } {
            let block = build_block_envelope_v3(chain, h, txs).unwrap();
            validate_dormant_native_v3_monetary_body_preflight(&block, chain).unwrap();
            return block;
        }
    }
    panic!("missing work for the control")
}

fn passes<T, E: std::fmt::Display>(outcome: Result<T, E>, refusal: &str) -> bool {
    match outcome {
        Ok(_) => true,
        Err(e) => {
            assert!(e.to_string().contains(refusal), "{e}");
            false
        }
    }
}

fn check_transport(block: &BlockEnvelopeV3, root: &str) -> [bool; 2] {
    let chain = &block.chain_id;
    let request = DirectGetBlockRequestV1 {
        version: DIRECT_GETBLOCK_PROTOCOL_V1,
        chain_id: chain.clone(),
        request_id: format!("getblock:peerA:{}:1", block.hash),
        requesting_peer_id: "peerA".into(),
        requested_peer_id: "peerB".into(),
        block_hash: block.hash.clone(),
    };
    let bytes = serde_json::to_vec(&NativeV3GetBlockCandidateResponse {
        version: NATIVE_V3_GETBLOCK_CANDIDATE_VERSION,
        chain_id: chain.clone(),
        request_id: request.request_id.clone(),
        responding_peer_id: request.requested_peer_id.clone(),
        block_hash: block.hash.clone(),
        block: Some(block.clone()),
    })
    .unwrap();
    let wire =
        decode_native_v3_getblock_candidate_response(&bytes, &request, chain, "peerA", "peerB");
    if let Err(e) = &wire {
        assert_eq!(
            *e,
            DirectGetBlockWireError::Invalid("native-v3 PulseHash PoW invalid")
        );
    }
    // Exercise the typed planner independently, even if the decoder refused it.
    let mut sync = NativeV3SyncRecovery::new(chain, START, root).unwrap();
    let now = Instant::now();
    sync.enqueue_missing(&block.hash, now).unwrap();
    let peer = "12D3KooWQK1wnefoLrcVHbbnf5tLzbopUd3K3bFAoJpA7YJgL5pV"
        .parse()
        .unwrap();
    let plan = sync.plan_fetches(&[peer], now, &|_| false);
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].hash, block.hash);
    let staged = sync.on_candidate(&block.hash, &peer, Some(block.clone()), now, &|_| false);
    if let Err(e) = &staged {
        assert_eq!(*e, NativeV3SyncError::InvalidCandidate);
    }
    let report = sync.report();
    assert_eq!(report.awaiting_consensus, usize::from(staged.is_ok()));
    assert_eq!(report.accepted, 0);
    [wire.is_ok(), staged.is_ok()]
}

fn generic_checks(chain: &str, pin: &str, work: Work, refusal: &str) -> [bool; 9] {
    let genesis = dormant_native_genesis_envelope_v3_ns(chain, START).unwrap();
    let root = &genesis.hash;
    assert_eq!(root, pin);
    let block = self::block(chain, root, 1, work);
    let id = &block.hash;
    let child = self::block(chain, id, 2, work);
    let headers = BTreeMap::from([
        (root.clone(), genesis.header),
        (id.clone(), block.header.clone()),
    ]);
    let selected = BTreeMap::from([(root.clone(), None), (id.clone(), Some(root.clone()))]);
    let now = child.header.timestamp_ns;
    let [wire, planner] = check_transport(&block, root);
    [
        passes(
            preflight_v3_candidate_context(&block, chain, root, &headers, &selected, now),
            refusal,
        ),
        passes(
            preflight_v3_candidate_context(&child, chain, id, &headers, &selected, now),
            refusal,
        ),
        passes(
            verify_dormant_native_v3_parent_dag(
                chain,
                START,
                root,
                &child.header.parents,
                &headers,
            ),
            refusal,
        ),
        passes(
            build_dormant_v3_pre_nonce_template(
                chain,
                child.header.parents,
                id,
                &headers,
                &selected,
                now,
                now,
                2,
                child.transactions,
            ),
            refusal,
        ),
        passes(
            selected_parent_retarget_window_v3_ns(chain, id, &headers, &selected),
            refusal,
        ),
        wire,
        planner,
        passes(
            NativeV3HeaderRestoreRecordV2::from_verified_header(
                chain,
                block.header.clone(),
                START,
                root,
            ),
            refusal,
        ),
        passes(
            NativeV3EnvelopeRestoreRecordV1::from_verified_envelope(block, chain, START, root),
            refusal,
        ),
    ]
}

#[test]
fn only_pulsehash_work_passes_and_dedicated_d8_identities_never_do() {
    const NO_WORK: &str = "exceeds the canonical compact target";
    const FORBIDDEN: &str = "generic v3 proof check forbidden";

    let control = "historical-native-v3-control";
    let root = dormant_native_genesis_envelope_v3_ns(control, START)
        .unwrap()
        .hash;
    // KHeavyHash work passes none of the nine checks, on any chain.
    let old = generic_checks(control, &root, Work::KHeavyHashOnly, NO_WORK);
    assert_eq!(old, [false; 9]);
    let selected = generic_checks(control, &root, Work::PulseHash, "");
    assert_eq!(selected, [true; 9]);
    let mut results = Vec::new();
    for raw in [
        include_str!("../../../../docs/fixtures/pulsehash_v1_1_atomic_d8.json"),
        include_str!("../../../../docs/fixtures/pulsehash_v1_1_maturity_d8.json"),
        include_str!("../../../../docs/fixtures/pulsehash_v1_1_k32_d8.json"),
        include_str!("../../../../docs/fixtures/pulsehash_v1_1_k32_settlement.json"),
    ] {
        let fields: Value = serde_json::from_str(raw).unwrap();
        let chain = fields["chain"].as_str().unwrap();
        let root = fields["root"]
            .as_str()
            .or_else(|| fields["genesis"].as_str())
            .unwrap();
        for work in [Work::KHeavyHashOnly, Work::PulseHash] {
            results.push(generic_checks(chain, root, work, FORBIDDEN));
        }
    }
    assert_eq!(results, [[false; 9]; 8]);

    // Rebuild a canonical control at START for each reserved ID. Using the
    // fixture's timestamp or the retired flat root could mask a PoW bypass
    // behind an unrelated ancestry error.
    for raw in [
        include_str!("../../../../docs/fixtures/offline_genesis_1049.json"),
        include_str!("../../../../docs/fixtures/offline_genesis_1049_tree.json"),
        include_str!("../../../../docs/fixtures/offline_genesis_1049_rules.json"),
        include_str!("../../../../docs/fixtures/offline_genesis_1049_depth.json"),
        include_str!("../../../../docs/fixtures/offline_genesis_1049_blue.json"),
    ] {
        let fields: Value = serde_json::from_str(raw).unwrap();
        let chain = fields["effective_id"].as_str().unwrap();
        let root = dormant_native_genesis_envelope_v3_ns(chain, START)
            .unwrap()
            .hash;
        for work in [Work::KHeavyHashOnly, Work::PulseHash] {
            let checks = generic_checks(chain, &root, work, FORBIDDEN);
            assert_eq!(checks, [false; 9], "offline identity {chain}");
        }
    }
}

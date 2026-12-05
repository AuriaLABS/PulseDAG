#![no_main]

use std::{collections::HashMap, sync::OnceLock};

use libfuzzer_sys::fuzz_target;
use pulsedag_core::{
    protocol::ProtocolActivationIdentity,
    types::{compute_block_hash, compute_merkle_root, Block, BlockHeader, Transaction, TxOutput},
    GHOSTDAG_V1_ORDERING_VERSION,
};
use pulsedag_p2p::messages::{
    build_compact_block_announcement_v1, decode_authorized_compact_relay_tip_v1,
    encode_network_message_with_compact_relay_v1,
    fast_sync_carrier_v1::{
        encode_network_message_with_fast_sync_v1, FastSyncCapabilitiesV1, FastSyncCarrierV1,
        FastSyncWireV1, P2P_FAST_SYNC_CONTRACT_VERSION,
    },
    fast_sync_runtime_v1::{decode_authorized_fast_sync_tip_v1, FastSyncRuntimeSessionBookV1},
    plan_compact_block_reconstruction_v1, CompactBlockReconstructionPlanV1,
    CompactBlockReconstructionRequestStateV1, CompactRelayCapabilitiesV1, CompactRelayCarrierV1,
    CompactRelayRuntimeSessionBookV1, CompactRelayRuntimeSessionErrorV1, CompactRelayWireV1,
    NetworkMessage, COMPACT_RELAY_MAX_INFLIGHT_PER_PEER_V1, P2P_WIRE_MAX_INVENTORY_ITEMS_V1,
};

const CHAIN: &str = "pulsedag-fuzz-session-testnet";
const LOCAL: &str = "peerB";
const PEERS: [&str; 4] = [
    "peerA",
    "peerC",
    "peerB",
    "peer-with-a-much-longer-identifier",
];
const MAX_STEPS: usize = 256;
/// More small reconstruction states than the per-peer in-flight quota.
const SMALL_STATES: usize = COMPACT_RELAY_MAX_INFLIGHT_PER_PEER_V1 + 6;
/// Large states (maximum inventory, almost nothing known) to reach the
/// retained-byte budgets.
const LARGE_STATES: usize = 8;

struct Fixture {
    identity: ProtocolActivationIdentity,
    fast_caps: FastSyncCapabilitiesV1,
    compact_caps: CompactRelayCapabilitiesV1,
    compact_messages: Vec<Vec<u8>>,
    fast_messages: Vec<Vec<u8>>,
    in_flight_states: Vec<CompactBlockReconstructionRequestStateV1>,
}

fn transaction(txid: &str) -> Transaction {
    Transaction {
        txid: txid.into(),
        version: 1,
        inputs: vec![],
        outputs: vec![TxOutput {
            address: "recipient".into(),
            amount: 1,
        }],
        fee: 0,
        nonce: 0,
    }
}

/// A genuine reconstruction request: a valid compact announcement planned
/// against a mempool that knows every transaction except the last one
/// (large states therefore retain many known transactions).
fn request_state(tag: &str, tx_count: usize) -> CompactBlockReconstructionRequestStateV1 {
    let transactions: Vec<Transaction> = (0..tx_count)
        .map(|index| transaction(&format!("{tag}-tx-{index}")))
        .collect();
    let header = BlockHeader {
        version: 1,
        parents: vec!["parent-a".into(), "parent-b".into()],
        timestamp: 1,
        difficulty: 1,
        nonce: 1,
        merkle_root: compute_merkle_root(&transactions),
        state_root: "state".into(),
        blue_score: 2,
        height: 2,
    };
    let block = Block {
        hash: compute_block_hash(&header),
        header,
        transactions,
    };
    let announcement = build_compact_block_announcement_v1(&block).expect("fixture announcement");
    let known: HashMap<_, _> = block
        .transactions
        .iter()
        .take(tx_count - 1)
        .map(|tx| (tx.txid.clone(), tx.clone()))
        .collect();
    match plan_compact_block_reconstruction_v1(&announcement, &known).expect("fixture plan") {
        CompactBlockReconstructionPlanV1::RequestTransactions(state) => state,
        other => panic!("fixture must need transactions: {other:?}"),
    }
}

fn fixture() -> &'static Fixture {
    static FIXTURE: OnceLock<Fixture> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let identity = ProtocolActivationIdentity::activated_v2(
            CHAIN.to_string(),
            "11".repeat(32),
            GHOSTDAG_V1_ORDERING_VERSION.to_string(),
        );
        let fast_caps = FastSyncCapabilitiesV1 {
            contract_version: P2P_FAST_SYNC_CONTRACT_VERSION,
            chain_id: CHAIN.to_string(),
            genesis_hash: identity.genesis_hash.clone(),
            protocol_fingerprint: identity.fingerprint().expect("fixture fingerprint"),
            manifest_version: 1,
            protocol_snapshot_bundle_format_version: 2,
            storage_schema_version: 1,
            payload_encoding: "bincode-1.3-fast-sync-bundle-v1".to_string(),
            max_chunk_bytes: 24 * 1024,
            max_commitments_per_page: 256,
        };
        let compact_caps = CompactRelayCapabilitiesV1::canonical(CHAIN);
        let tips = NetworkMessage::Tips {
            chain_id: CHAIN.into(),
            tips: Vec::new(),
            inventory: None,
        };
        let compact = |chain: &str, wire: CompactRelayWireV1| {
            encode_network_message_with_compact_relay_v1(
                &tips,
                Some(&CompactRelayCarrierV1 {
                    target_peer_id: LOCAL.into(),
                    chain_id: chain.into(),
                    wire,
                }),
            )
            .expect("fixture compact message")
        };
        let fast = |wire: FastSyncWireV1| {
            encode_network_message_with_fast_sync_v1(
                &tips,
                Some(&FastSyncCarrierV1 {
                    target_peer_id: LOCAL.into(),
                    wire,
                }),
            )
            .expect("fixture fast-sync message")
        };
        let mut fast_other = fast_caps.clone();
        fast_other.storage_schema_version += 1;
        let valid_caps = compact(
            CHAIN,
            CompactRelayWireV1::Capabilities(compact_caps.clone()),
        );
        // The encoder refuses inconsistent chains, so derive the foreign-chain
        // carrier by rewriting the chain id in a valid message.
        let foreign = String::from_utf8(valid_caps.clone())
            .expect("JSON carrier")
            .replace(CHAIN, "pulsedag-fuzz-foreign-chain")
            .into_bytes();
        Fixture {
            compact_messages: vec![
                valid_caps,
                compact(CHAIN, CompactRelayWireV1::CapabilityProbe),
                foreign,
                serde_json::to_vec(&tips).expect("legacy tips"),
            ],
            fast_messages: vec![
                fast(FastSyncWireV1::Capabilities(fast_caps.clone())),
                fast(FastSyncWireV1::CapabilityProbe {
                    chain_id: CHAIN.into(),
                }),
                fast(FastSyncWireV1::GetTransferSummary {
                    chain_id: CHAIN.into(),
                }),
                fast(FastSyncWireV1::Capabilities(fast_other)),
            ],
            in_flight_states: (0..SMALL_STATES)
                .map(|i| request_state(&format!("small-{i}"), 3))
                .chain(
                    (0..LARGE_STATES).map(|i| {
                        request_state(&format!("large-{i}"), P2P_WIRE_MAX_INVENTORY_ITEMS_V1)
                    }),
                )
                .collect(),
            identity,
            fast_caps,
            compact_caps,
        }
    })
}

/// Picks a fixture message and applies up to 15 byte patches, so mutations
/// stay close to valid carriers and reach session logic.
fn message(menu: &[Vec<u8>], pick: u8, patches: &[u8]) -> Vec<u8> {
    let mut bytes = menu[usize::from(pick) % menu.len()].clone();
    for patch in patches.chunks_exact(3) {
        if bytes.is_empty() {
            break;
        }
        let at = usize::from(u16::from_le_bytes([patch[0], patch[1]])) % bytes.len();
        match patch[2] {
            0 => {
                bytes.remove(at);
            }
            1 => bytes.insert(at, b'"'),
            v => bytes[at] = v,
        }
    }
    bytes
}

// Stateful session fuzzing: a sequence of inbound carriers from several peers,
// with route authorization and disconnects, against the real compact-relay and
// fast-sync session books. Invariants are checked after every step.
fuzz_target!(|data: &[u8]| {
    let fx = fixture();
    let mut compact = CompactRelayRuntimeSessionBookV1::default();
    compact
        .configure_local(CHAIN, fx.compact_caps.clone())
        .expect("compact local capabilities");
    let mut fast = FastSyncRuntimeSessionBookV1::default();
    fast.configure_local(&fx.identity, fx.fast_caps.clone())
        .expect("fast-sync local capabilities");

    let mut rest = data;
    for _ in 0..MAX_STEPS {
        let [op, sel, pick, n, tail @ ..] = rest else {
            break;
        };
        let take = (usize::from(n & 0x0f) * 3).min(tail.len());
        let (patches, next) = tail.split_at(take);
        rest = next;

        let peer = PEERS[usize::from(sel & 3)];
        let source = if sel & 0x04 == 0 { Some(peer) } else { None };
        let authorized = sel & 0x08 == 0;
        match op % 5 {
            0 => {
                let before = format!("{compact:?}");
                let bytes = message(&fx.compact_messages, *pick, patches);
                let result = decode_authorized_compact_relay_tip_v1(
                    &bytes,
                    source,
                    LOCAL,
                    &mut compact,
                    authorized,
                );
                if source.is_none() || !authorized {
                    assert!(matches!(result, Ok(None)), "gated route must not decode");
                    assert_eq!(
                        before,
                        format!("{compact:?}"),
                        "gated route mutated sessions"
                    );
                }
                if let Ok(Some((from, _))) = result {
                    assert_eq!(Some(from.as_str()), source);
                }
            }
            1 => {
                let before = format!("{fast:?}");
                let bytes = message(&fx.fast_messages, *pick, patches);
                let result = decode_authorized_fast_sync_tip_v1(
                    &bytes,
                    source,
                    LOCAL,
                    &fx.identity,
                    &mut fast,
                    authorized,
                );
                if source.is_none() || !authorized {
                    assert!(matches!(result, Ok(None)), "gated route must not decode");
                    assert_eq!(before, format!("{fast:?}"), "gated route mutated sessions");
                }
                if let Ok(Some((from, _))) = result {
                    assert_eq!(Some(from.as_str()), source);
                }
            }
            3 => {
                // Register a genuine reconstruction request for this peer.
                let state = &fx.in_flight_states[usize::from(*pick) % fx.in_flight_states.len()];
                let before = compact.in_flight_count(peer);
                let was_authorized = compact.peer_session_authorized(peer);
                match compact.register_in_flight(peer, state.clone()) {
                    Ok(()) => {
                        assert!(was_authorized, "in-flight registered without a session");
                        assert_eq!(compact.in_flight_count(peer), before + 1);
                        assert!(matches!(
                            compact.register_in_flight(peer, state.clone()),
                            Err(CompactRelayRuntimeSessionErrorV1::InFlightAlreadyExists { .. })
                        ));
                    }
                    Err(error) => {
                        assert_eq!(compact.in_flight_count(peer), before);
                        if !was_authorized {
                            assert!(matches!(
                                error,
                                CompactRelayRuntimeSessionErrorV1::PeerCapabilitySessionMissing { .. }
                            ));
                        }
                        if matches!(
                            error,
                            CompactRelayRuntimeSessionErrorV1::InFlightLimitExceeded { .. }
                        ) {
                            assert_eq!(before, COMPACT_RELAY_MAX_INFLIGHT_PER_PEER_V1);
                        }
                    }
                }
            }
            4 => {
                let state = &fx.in_flight_states[usize::from(*pick) % fx.in_flight_states.len()];
                let before = compact.in_flight_count(peer);
                let removed = compact.abandon_in_flight(peer, &state.request.block_hash);
                assert_eq!(compact.in_flight_count(peer), before - usize::from(removed));
            }
            _ => {
                compact.peer_disconnected(peer);
                fast.peer_disconnected(peer);
                assert!(!compact.peer_session_authorized(peer));
                assert!(!fast.peer_session_authorized(peer));
                assert_eq!(compact.in_flight_count(peer), 0);
            }
        }

        for p in PEERS {
            if compact.peer_session_authorized(p) {
                assert!(compact.remote_capabilities(p).is_some());
            }
            if fast.peer_session_authorized(p) {
                assert!(fast.remote_capabilities(p).is_some());
            }
            assert!(compact.in_flight_count(p) <= COMPACT_RELAY_MAX_INFLIGHT_PER_PEER_V1);
            if compact.in_flight_count(p) > 0 {
                assert!(
                    compact.peer_session_authorized(p),
                    "in-flight state outlived its session"
                );
            }
        }
    }
});

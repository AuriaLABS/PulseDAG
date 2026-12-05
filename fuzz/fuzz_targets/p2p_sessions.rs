#![no_main]

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use pulsedag_core::{protocol::ProtocolActivationIdentity, GHOSTDAG_V1_ORDERING_VERSION};
use pulsedag_p2p::messages::{
    decode_authorized_compact_relay_tip_v1, encode_network_message_with_compact_relay_v1,
    fast_sync_carrier_v1::{
        encode_network_message_with_fast_sync_v1, FastSyncCapabilitiesV1, FastSyncCarrierV1,
        FastSyncWireV1, P2P_FAST_SYNC_CONTRACT_VERSION,
    },
    fast_sync_runtime_v1::{decode_authorized_fast_sync_tip_v1, FastSyncRuntimeSessionBookV1},
    CompactRelayCapabilitiesV1, CompactRelayCarrierV1, CompactRelayRuntimeSessionBookV1,
    CompactRelayWireV1, NetworkMessage, COMPACT_RELAY_MAX_INFLIGHT_PER_PEER_V1,
};

const CHAIN: &str = "pulsedag-fuzz-session-testnet";
const LOCAL: &str = "peerB";
const PEERS: [&str; 4] = [
    "peerA",
    "peerC",
    "peerB",
    "peer-with-a-much-longer-identifier",
];
const MAX_STEPS: usize = 64;

struct Fixture {
    identity: ProtocolActivationIdentity,
    fast_caps: FastSyncCapabilitiesV1,
    compact_caps: CompactRelayCapabilitiesV1,
    compact_messages: Vec<Vec<u8>>,
    fast_messages: Vec<Vec<u8>>,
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
        match op % 3 {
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
        }
    }
});

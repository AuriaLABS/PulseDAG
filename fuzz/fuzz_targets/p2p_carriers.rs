#![no_main]

use std::collections::HashMap;

use libfuzzer_sys::fuzz_target;
use pulsedag_p2p::messages::{
    decode_network_message_with_compact_relay_for_peer_v1,
    decode_network_message_with_compact_relay_v1,
    decode_network_message_with_protocol_sync_for_peer_v1,
    decode_network_message_with_protocol_sync_v1,
    fast_sync_carrier_v1::{
        decode_network_message_with_fast_sync_for_peer_v1, decode_network_message_with_fast_sync_v1,
    },
    plan_compact_block_reconstruction_for_chain_v1, validate_compact_block_announcement_for_chain_v1,
    CompactRelayWireV1, COMPACT_RELAY_TRANSPORT_MAX_BYTES_V1,
};

const CHAIN: &str = "pulsedag-testnet-v3";
const LOCAL: &str = "peerB";

// Carrier decoders not covered by p2p_message: compact relay, protocol sync
// and fast sync, in broadcast and peer-addressed form. A decoded compact block
// announcement is pushed through chain validation (header PoW included) and
// reconstruction planning with an empty mempool.
fuzz_target!(|data: &[u8]| {
    if let Ok(decoded) = decode_network_message_with_compact_relay_v1(data) {
        if let Some(carrier) = decoded.compact_relay {
            assert!(data.len() <= COMPACT_RELAY_TRANSPORT_MAX_BYTES_V1);
            if let CompactRelayWireV1::Announce(announcement) = carrier.wire {
                let _ = validate_compact_block_announcement_for_chain_v1(&announcement, CHAIN);
                let _ = plan_compact_block_reconstruction_for_chain_v1(
                    &announcement,
                    &HashMap::new(),
                    CHAIN,
                );
            }
        }
    }
    let _ = decode_network_message_with_compact_relay_for_peer_v1(data, LOCAL);
    let _ = decode_network_message_with_protocol_sync_v1(data);
    let _ = decode_network_message_with_protocol_sync_for_peer_v1(data, LOCAL);
    let _ = decode_network_message_with_fast_sync_v1(data);
    let _ = decode_network_message_with_fast_sync_for_peer_v1(data, LOCAL);
});

#![no_main]

use libfuzzer_sys::fuzz_target;
use pulsedag_p2p::messages::direct_getblock_v1::{
    decode_direct_getblock_request, decode_direct_getblock_response, DirectGetBlockRequestV1,
    DIRECT_GETBLOCK_PROTOCOL_V1, DIRECT_GETBLOCK_REQUEST_MAX_BYTES,
    DIRECT_GETBLOCK_RESPONSE_MAX_BYTES,
};

const CHAIN: &str = "pulsedag-testnet-v3";
const REMOTE: &str = "peerA";
const LOCAL: &str = "peerB";

fuzz_target!(|data: &[u8]| {
    let decoded = decode_direct_getblock_request(data, CHAIN, REMOTE, LOCAL);
    if data.is_empty() || data.len() > DIRECT_GETBLOCK_REQUEST_MAX_BYTES {
        assert!(decoded.is_err());
    }
    if decoded.is_ok() {
        assert!(decode_direct_getblock_request(data, "foreign", REMOTE, LOCAL).is_err());
        assert!(decode_direct_getblock_request(data, CHAIN, "wrongPeer", LOCAL).is_err());
        assert!(decode_direct_getblock_request(data, CHAIN, REMOTE, "wrongPeer").is_err());
    }

    let expected = DirectGetBlockRequestV1 {
        version: DIRECT_GETBLOCK_PROTOCOL_V1,
        chain_id: CHAIN.into(),
        request_id: format!("getblock:peerA:{}:42:1", "a".repeat(64)),
        requesting_peer_id: REMOTE.into(),
        requested_peer_id: LOCAL.into(),
        block_hash: "a".repeat(64),
    };
    let reply = decode_direct_getblock_response(data, &expected, LOCAL);
    if data.is_empty() || data.len() > DIRECT_GETBLOCK_RESPONSE_MAX_BYTES {
        assert!(reply.is_err());
    }
    if reply.is_ok() {
        assert!(decode_direct_getblock_response(data, &expected, "wrongPeer").is_err());
    }
});

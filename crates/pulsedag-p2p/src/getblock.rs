//! Peer-addressed GetBlock requests: local request IDs, failed-transport
//! cleanup, sanitized direct GetBlock event summaries, the legacy GetBlock
//! gossip policy and the outbound-only direct GetBlock behaviour.

use super::{InnerState, NetworkMessage};
use crate::messages::direct_getblock_codec_v1::{
    DirectGetBlockRawCodecV1, DIRECT_GETBLOCK_STREAM_PROTOCOL_V1,
};
use crate::messages::direct_getblock_pending_v1::{
    DIRECT_GETBLOCK_REQUEST_TTL, MAX_DIRECT_GETBLOCK_INFLIGHT_GLOBAL,
};
use libp2p::request_response::{self, ProtocolSupport};
use libp2p::{PeerId, StreamProtocol};
use pulsedag_core::{errors::PulseError, types::Hash as PulseHash};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OutstandingGetBlockRequest {
    pub(super) request_id: String,
    pub(super) target_peer_id: String,
    pub(super) block_hash: PulseHash,
    pub(super) completed: bool,
}

pub(super) fn peer_addressed_getblock_local_request_id(
    peer_id: &str,
    hash: &PulseHash,
    sent_at: u64,
    sequence: u64,
) -> String {
    format!("getblock:{peer_id}:{hash}:{sent_at}:{sequence}")
}

// Must be called with the same mutex held as outstanding_getblock_requests.
// Keep this counter separate from getblock_requests_sent_total: failed
// queue submissions roll back that statistic, but must NEVER roll back an ID
// already observed by another concurrent caller.
pub(super) fn reserve_peer_addressed_getblock_local_request_id(
    inner: &mut InnerState,
    peer_id: &str,
    hash: &PulseHash,
    sent_at: u64,
) -> Result<String, PulseError> {
    let sequence = inner
        .peer_addressed_getblock_local_sequence
        .checked_add(1)
        .ok_or_else(|| {
            PulseError::Internal("GetBlock local request ID sequence exhausted".into())
        })?;
    let request_id = peer_addressed_getblock_local_request_id(peer_id, hash, sent_at, sequence);
    if inner
        .outstanding_getblock_requests
        .contains_key(&request_id)
    {
        return Err(PulseError::Internal(
            "duplicate GetBlock local request ID; refusing to overwrite inflight request".into(),
        ));
    }
    inner.peer_addressed_getblock_local_sequence = sequence;
    Ok(request_id)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerAddressedBlockRequest {
    pub request_id: String,
    pub requested_peer_id: String,
    pub block_hash: PulseHash,
    pub sent_at: u64,
}

/// On a real Noise outbound failure, evict ONLY the locally minted matching
/// outstanding request. Do not treat a transport failure as a Missing response,
/// and do not consume another peer/hash ticket or rewind the monotonic ID.
pub(super) fn clear_failed_noise_getblock_local_request(
    inner: &Arc<Mutex<InnerState>>,
    original: &PeerAddressedBlockRequest,
) -> bool {
    let Ok(mut guard) = inner.lock() else {
        return false;
    };
    let is_exact = guard
        .outstanding_getblock_requests
        .get(&original.request_id)
        .is_some_and(|pending| {
            !pending.completed
                && pending.request_id == original.request_id
                && pending.target_peer_id == original.requested_peer_id
                && pending.block_hash == original.block_hash
        });
    if is_exact {
        guard
            .outstanding_getblock_requests
            .remove(&original.request_id);
        guard.peer_addressed_getblock_transport_error_total = guard
            .peer_addressed_getblock_transport_error_total
            .saturating_add(1);
    }
    is_exact
}

/// A failed Gossipsub publication is a transport failure, not a Missing
/// response. Release only the exact daemon-local pending request; the daemon
/// retains ownership of retry policy. The direct Noise sender remains hard OFF.
pub(super) fn clear_failed_gossipsub_getblock_publish(
    inner: &Arc<Mutex<InnerState>>,
    peer_id: &str,
    hash: &PulseHash,
    request_id: &str,
) -> bool {
    let original = PeerAddressedBlockRequest {
        request_id: request_id.to_string(),
        requested_peer_id: peer_id.to_string(),
        block_hash: hash.clone(),
        sent_at: 0,
    };
    clear_failed_noise_getblock_local_request(inner, &original)
}

/// No live GetBlock request or response is authorized in the current runtime.
/// Record only authenticated metadata for unexpected request-response events:
/// raw 8 MiB response bodies, block bytes and remote JSON must never be
/// formatted through the generic SwarmEvent debug logging fallback.
pub(super) fn direct_getblock_event_payload_summary_v1(
    kind: &'static str,
    authenticated_peer: &PeerId,
    raw: &[u8],
) -> String {
    format!(
        "direct-getblock-rejected:{kind}:peer={authenticated_peer}:bytes={}",
        raw.len()
    )
}

pub(super) fn summarize_unapproved_direct_getblock_event_v1(
    event: &request_response::Event<Vec<u8>, Vec<u8>>,
) -> String {
    match event {
        request_response::Event::Message { peer, message, .. } => match message {
            request_response::Message::Request { request, .. } => {
                direct_getblock_event_payload_summary_v1("inbound-request", peer, request)
            }
            request_response::Message::Response { response, .. } => {
                direct_getblock_event_payload_summary_v1("unsolicited-response", peer, response)
            }
        },
        request_response::Event::OutboundFailure { peer, .. } => {
            format!("direct-getblock-rejected:outbound-failure:peer={peer}")
        }
        request_response::Event::InboundFailure { peer, .. } => {
            format!("direct-getblock-rejected:inbound-failure:peer={peer}")
        }
        request_response::Event::ResponseSent { peer, .. } => {
            format!("direct-getblock-rejected:unexpected-response-sent:peer={peer}")
        }
    }
}

pub(super) type DirectGetBlockSwarmBehaviourV1 =
    request_response::Behaviour<DirectGetBlockRawCodecV1>;

// REVIEW GATE: this transport switch is intentionally OFF in all deployed
// binaries. A separate reviewed PR must approve inbound Full support,
// remove the legacy GetBlockFrom broadcaster, and pass real 5N>=32 recovery
// before changing this value. It is not a public testnet launch flag.
pub(super) const DIRECT_GETBLOCK_LIVE_REQUESTS_ENABLED: bool = false;

// Testable independent transition policy. Production direct GetBlock remains OFF.
// If explicitly enabled in the future, no legacy GetBlock gossip fallback.
pub(super) fn enforce_getblock_legacy_broadcast_policy(
    direct_requests_live: bool,
) -> Result<(), PulseError> {
    if direct_requests_live {
        return Err(PulseError::Internal(
            "unauthorized legacy GetBlock gossip fallback while direct Noise recovery is enabled"
                .into(),
        ));
    }
    Ok(())
}

// The direct Noise responder does not enter dispatch_network_message_with_transport_peer.
// Once direct GetBlock is explicitly enabled, legacy Gossipsub GetBlock
// requests AND BlockData responses cannot grant recovery authority.
pub(super) fn reject_legacy_getblock_gossip_when_direct_enabled(
    direct_requests_live: bool,
    message: &NetworkMessage,
) -> bool {
    direct_requests_live
        && matches!(
            message,
            NetworkMessage::GetBlock { .. } | NetworkMessage::BlockData { .. }
        )
}

pub(super) fn direct_getblock_outbound_only_behaviour_v1() -> DirectGetBlockSwarmBehaviourV1 {
    request_response::Behaviour::with_codec(
        DirectGetBlockRawCodecV1,
        [(
            StreamProtocol::new(DIRECT_GETBLOCK_STREAM_PROTOCOL_V1),
            ProtocolSupport::Outbound,
        )],
        request_response::Config::default()
            .with_request_timeout(DIRECT_GETBLOCK_REQUEST_TTL)
            .with_max_concurrent_streams(MAX_DIRECT_GETBLOCK_INFLIGHT_GLOBAL),
    )
}

#[cfg(test)]
mod direct_getblock_swarm_event_sanitization_tests {
    use super::*;
    use libp2p::identity;

    #[test]
    fn does_not_log_untrusted_large_raw_getblock_payloads() {
        let peer = PeerId::from(identity::Keypair::generate_ed25519().public());
        let mut secret = vec![b'X'; 8 * 1024 * 1024];
        secret[..16].copy_from_slice(b"SECRET-DO-NOTLOG");
        for kind in ["inbound-request", "unsolicited-response"] {
            let summary = direct_getblock_event_payload_summary_v1(kind, &peer, &secret);
            assert!(summary.len() < 200, "event log must be bounded");
            assert!(summary.contains(&format!("peer={peer}")));
            assert!(summary.contains("bytes=8388608"));
            assert!(!summary.contains("SECRET"));
            assert!(!summary.contains("XXXX"));
        }
    }
}

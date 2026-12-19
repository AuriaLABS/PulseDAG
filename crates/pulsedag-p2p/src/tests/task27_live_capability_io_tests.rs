
    use super::*;
    use crate::messages::{
        attach_protocol_sync_carrier_v1, ProtocolMessageClassV1, ProtocolPeerRouteActionV1,
        ProtocolSyncCarrierV1, SelectedChainLocatorV1, P2P_DAG_SYNC_CONTRACT_VERSION,
        P2P_PROTOCOL_CAPABILITIES_VERSION,
    };
    use pulsedag_core::{
        ProtocolActivationIdentity, CONSENSUS_METADATA_SCHEMA_VERSION,
        GHOSTDAG_V1_FINALITY_POLICY_VERSION, GHOSTDAG_V1_ORDERING_VERSION,
    };

    const CHAIN_ID: &str = "task27-live-capability-io";

    fn capabilities() -> ProtocolCapabilitiesV1 {
        ProtocolCapabilitiesV1 {
            capabilities_version: P2P_PROTOCOL_CAPABILITIES_VERSION,
            protocol_identity: ProtocolActivationIdentity::activated_v2(
                CHAIN_ID.to_string(),
                "11".repeat(32),
                GHOSTDAG_V1_ORDERING_VERSION.to_string(),
            ),
            consensus_metadata_schema_version: CONSENSUS_METADATA_SCHEMA_VERSION,
            finality_policy_version: GHOSTDAG_V1_FINALITY_POLICY_VERSION.to_string(),
            supports_dag_frontier: true,
            supports_consensus_metadata: true,
            high_cadence_allowed: false,
        }
    }

    fn get_tips() -> NetworkMessage {
        NetworkMessage::GetTips {
            chain_id: CHAIN_ID.to_string(),
            inventory: None,
        }
    }

    #[test]
    fn unconfigured_codec_preserves_legacy_tip_bytes() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let message = get_tips();
        assert_eq!(
            encode_network_message_for_transport(&inner, &message).unwrap(),
            serde_json::to_vec(&message).unwrap()
        );
    }

    #[test]
    fn authenticated_carrier_authorizes_peer_after_explicit_local_configuration() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        {
            let mut guard = inner.lock().unwrap();
            guard.chain_id = CHAIN_ID.to_string();
            guard
                .protocol_capability_transport
                .configure_local_capabilities(CHAIN_ID, capabilities())
                .unwrap();
        }
        let mut remote = ProtocolCapabilityTransportV1::default();
        remote
            .configure_local_capabilities(CHAIN_ID, capabilities())
            .unwrap();
        let wire = remote.encode_tip_message(&get_tips()).unwrap();
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();

        dispatch_network_message(CHAIN_ID, &wire, Some("peer-v2"), &inner, &inbound_tx);

        assert!(matches!(inbound_rx.try_recv(), Ok(InboundEvent::GetTips)));
        let guard = inner.lock().unwrap();
        assert_eq!(
            guard
                .protocol_capability_transport
                .route("peer-v2", ProtocolMessageClassV1::ProtocolV2Sync)
                .action,
            ProtocolPeerRouteActionV1::SendProtocolV2
        );
    }

    #[test]
    fn forwarded_capability_does_not_authorize_transport_and_enforces_aggregate_budget() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        {
            let mut guard = inner.lock().unwrap();
            guard.chain_id = CHAIN_ID.to_string();
            guard
                .protocol_capability_transport
                .configure_local_capabilities(CHAIN_ID, capabilities())
                .unwrap();
        }
        let mut remote = ProtocolCapabilityTransportV1::default();
        remote
            .configure_local_capabilities(CHAIN_ID, capabilities())
            .unwrap();
        let wire = remote.encode_tip_message(&get_tips()).unwrap();
        let (inbound_tx, _inbound_rx) = crate::inbound_channel();

        // Each authenticated author remains below its own budget, while their aggregate
        // exceeds the budget of the one directly connected propagation peer.
        for author_index in 0..2 {
            let author = format!("peer-author-{author_index}");
            for _ in 0..(PEER_MAX_INBOUND_MESSAGES_PER_WINDOW / 2 + 1) {
                dispatch_network_message_with_transport_peer(
                    CHAIN_ID,
                    &wire,
                    Some(author.as_str()),
                    Some("peer-transport"),
                    &inner,
                    &inbound_tx,
                );
            }
        }

        let guard = inner.lock().unwrap();
        assert!(guard.peer_message_rate_limited_count >= 1);
        assert_eq!(
            guard.last_drop_reason.as_deref(),
            Some("transport_peer_inbound_rate_limited")
        );
        assert!(guard
            .peer_book
            .get("peer-transport")
            .and_then(|health| health.last_rate_limited_unix)
            .is_some());
        for author in ["peer-author-0", "peer-author-1"] {
            assert!(guard
                .peer_book
                .get(author)
                .and_then(|health| health.last_rate_limited_unix)
                .is_none());
        }
        assert_eq!(
            guard
                .protocol_capability_transport
                .route("peer-transport", ProtocolMessageClassV1::ProtocolV2Sync)
                .action,
            ProtocolPeerRouteActionV1::HoldForCapabilities
        );
        for author in ["peer-author-0", "peer-author-1"] {
            assert_eq!(
                guard
                    .protocol_capability_transport
                    .route(author, ProtocolMessageClassV1::ProtocolV2Sync)
                    .action,
                ProtocolPeerRouteActionV1::HoldForCapabilities
            );
        }
    }

    #[test]
    fn forwarded_tip_carrier_cannot_inherit_transport_protocol_authorization() {
        const LOCAL_PEER: &str = "local-peer";
        const TRANSPORT_PEER: &str = "peer-transport";
        const FORWARDED_AUTHOR: &str = "peer-author";

        let inner = Arc::new(Mutex::new(InnerState::default()));
        {
            let mut guard = inner.lock().unwrap();
            guard.chain_id = CHAIN_ID.to_string();
            guard.peer_id = LOCAL_PEER.to_string();
            guard.connected_peers.push(TRANSPORT_PEER.to_string());
            guard
                .protocol_capability_transport
                .configure_local_capabilities(CHAIN_ID, capabilities())
                .unwrap();

            let mut direct_neighbor = ProtocolCapabilityTransportV1::default();
            direct_neighbor
                .configure_local_capabilities(CHAIN_ID, capabilities())
                .unwrap();
            let direct_capabilities = direct_neighbor
                .encode_tip_message(&NetworkMessage::Tips {
                    chain_id: CHAIN_ID.to_string(),
                    tips: Vec::new(),
                    inventory: None,
                })
                .unwrap();
            guard
                .protocol_capability_transport
                .decode_from_peer(TRANSPORT_PEER, &direct_capabilities)
                .unwrap();
            assert!(protocol_sync_peer_is_authorized(&guard, TRANSPORT_PEER));
        }

        let mut forwarded_author = ProtocolCapabilityTransportV1::default();
        forwarded_author
            .configure_local_capabilities(CHAIN_ID, capabilities())
            .unwrap();
        let base = forwarded_author
            .encode_tip_message(&NetworkMessage::Tips {
                chain_id: CHAIN_ID.to_string(),
                tips: vec!["forwarded-tip".to_string()],
                inventory: None,
            })
            .unwrap();
        let wire = attach_protocol_sync_carrier_v1(
            &base,
            &ProtocolSyncCarrierV1 {
                target_peer_id: LOCAL_PEER.to_string(),
                wire: ProtocolSyncWireV1::SelectedChainLocator(SelectedChainLocatorV1 {
                    contract_version: P2P_DAG_SYNC_CONTRACT_VERSION,
                    protocol_identity: capabilities().protocol_identity,
                    selected_tip: "forwarded-tip".to_string(),
                    locator: vec!["forwarded-tip".to_string(), "ancestor".to_string()],
                }),
            },
        )
        .unwrap();
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();

        dispatch_network_message_with_transport_peer(
            CHAIN_ID,
            &wire,
            Some(FORWARDED_AUTHOR),
            Some(TRANSPORT_PEER),
            &inner,
            &inbound_tx,
        );

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Tips { tips }) if tips == vec!["forwarded-tip".to_string()]
        ));
        assert!(
            inbound_rx.try_recv().is_err(),
            "forwarded Tips carrier must not inherit the direct transport peer's protocol authorization"
        );
    }

    #[test]
    fn unauthenticated_carrier_cannot_create_peer_authorization() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        {
            let mut guard = inner.lock().unwrap();
            guard.chain_id = CHAIN_ID.to_string();
            guard
                .protocol_capability_transport
                .configure_local_capabilities(CHAIN_ID, capabilities())
                .unwrap();
        }
        let mut remote = ProtocolCapabilityTransportV1::default();
        remote
            .configure_local_capabilities(CHAIN_ID, capabilities())
            .unwrap();
        let wire = remote.encode_tip_message(&get_tips()).unwrap();
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();

        dispatch_network_message(CHAIN_ID, &wire, None, &inner, &inbound_tx);

        assert!(matches!(inbound_rx.try_recv(), Ok(InboundEvent::GetTips)));
        let guard = inner.lock().unwrap();
        assert!(guard
            .protocol_capability_transport
            .eligible_v2_peers()
            .is_empty());
    }

    #[test]
    fn authenticated_cross_chain_tip_preserves_chain_mismatch_accounting() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        {
            let mut guard = inner.lock().unwrap();
            guard.chain_id = CHAIN_ID.to_string();
            guard
                .protocol_capability_transport
                .configure_local_capabilities(CHAIN_ID, capabilities())
                .unwrap();
        }
        let wire = serde_json::to_vec(&NetworkMessage::GetTips {
            chain_id: "different-chain".to_string(),
            inventory: None,
        })
        .unwrap();
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();

        dispatch_network_message(
            CHAIN_ID,
            &wire,
            Some("peer-wrong-chain"),
            &inner,
            &inbound_tx,
        );

        assert!(inbound_rx.try_recv().is_err());
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_chain_mismatch_dropped, 1);
        assert_eq!(guard.inbound_decode_failed, 0);
        assert!(guard
            .protocol_capability_transport
            .eligible_v2_peers()
            .is_empty());
    }

    #[test]
    fn final_transport_disconnect_revokes_v2_authorization() {
        let peer_key = identity::Keypair::generate_ed25519();
        let peer_id = PeerId::from(peer_key.public());
        let peer = peer_id.to_string();
        let inner = Arc::new(Mutex::new(InnerState::default()));
        {
            let mut guard = inner.lock().unwrap();
            guard.chain_id = CHAIN_ID.to_string();
            guard.active_connections.insert(peer.clone(), 1);
            guard
                .protocol_capability_transport
                .configure_local_capabilities(CHAIN_ID, capabilities())
                .unwrap();
            let mut remote = ProtocolCapabilityTransportV1::default();
            remote
                .configure_local_capabilities(CHAIN_ID, capabilities())
                .unwrap();
            let wire = remote.encode_tip_message(&get_tips()).unwrap();
            guard
                .protocol_capability_transport
                .decode_from_peer(&peer, &wire)
                .unwrap();
        }

        let mut pending = HashSet::new();
        let mut next_redial = HashMap::new();
        let mut backoff = HashMap::new();
        assert!(handle_connection_closed(
            &inner,
            &mut pending,
            &mut next_redial,
            &mut backoff,
            &peer_id,
            "test-disconnect".to_string(),
            "outbound",
        ));

        let guard = inner.lock().unwrap();
        assert_eq!(
            guard
                .protocol_capability_transport
                .route(&peer, ProtocolMessageClassV1::ProtocolV2Sync)
                .action,
            ProtocolPeerRouteActionV1::HoldForCapabilities
        );
    }

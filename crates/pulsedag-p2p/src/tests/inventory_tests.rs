
    #![allow(clippy::field_reassign_with_default)]

    use super::*;

    fn sample_tx(txid: &str) -> Transaction {
        Transaction {
            txid: txid.into(),
            version: 1,
            inputs: vec![],
            outputs: vec![],
            fee: 10,
            nonce: 1,
        }
    }

    fn sample_block(hash: &str) -> Block {
        Block {
            hash: hash.into(),
            header: pulsedag_core::types::BlockHeader {
                version: 1,
                parents: vec![],
                timestamp: 1,
                difficulty: 1,
                nonce: 1,
                merkle_root: "mr".into(),
                state_root: "sr".into(),
                blue_score: 1,
                height: 1,
            },
            transactions: vec![],
        }
    }

    #[test]
    fn block_inventory_messages_roundtrip() {
        let msg = NetworkMessage::InvBlock {
            chain_id: "testnet".into(),
            hashes: vec!["h1".into(), "h2".into()],
        };
        let bytes = serde_json::to_vec(&msg).expect("serialize inventory message");
        let decoded: NetworkMessage =
            serde_json::from_slice(&bytes).expect("deserialize inventory message");
        match decoded {
            NetworkMessage::InvBlock { chain_id, hashes } => {
                assert_eq!(chain_id, "testnet");
                assert_eq!(hashes, vec!["h1".to_string(), "h2".to_string()]);
            }
            _ => panic!("unexpected variant"),
        }
    }

    #[test]
    fn addressed_getheaders_is_delivered_only_to_target_peer() {
        let inner = Arc::new(Mutex::new(InnerState {
            peer_id: "target-peer".into(),
            ..InnerState::default()
        }));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let request = NetworkMessage::GetHeaders {
            chain_id: "testnet".into(),
            locator: vec!["common".into()],
            stop_hash: None,
            limit: 128,
            request_id: Some("selected-segment-7".into()),
            requested_peer_id: Some("target-peer".into()),
        };
        let wire = serde_json::to_vec(&request).expect("serialize addressed GetHeaders");
        dispatch_network_message(
            "testnet",
            &wire,
            Some("requesting-peer"),
            &inner,
            &inbound_tx,
        );
        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::GetHeaders {
                peer_id: Some(peer),
                request_id: Some(request_id),
                locator,
                ..
            }) if peer == "requesting-peer"
                && request_id == "selected-segment-7"
                && locator == vec!["common".to_string()]
        ));

        let wrong_target = NetworkMessage::GetHeaders {
            chain_id: "testnet".into(),
            locator: vec!["common".into()],
            stop_hash: None,
            limit: 128,
            request_id: Some("selected-segment-7".into()),
            requested_peer_id: Some("other-peer".into()),
        };
        let wire = serde_json::to_vec(&wrong_target).expect("serialize wrong-target GetHeaders");
        dispatch_network_message(
            "testnet",
            &wire,
            Some("requesting-peer"),
            &inner,
            &inbound_tx,
        );
        assert!(inbound_rx.try_recv().is_err());
    }

    #[test]
    fn addressed_headers_preserve_owner_and_request_id() {
        let inner = Arc::new(Mutex::new(InnerState {
            peer_id: "requesting-peer".into(),
            ..InnerState::default()
        }));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let block = sample_block("unused-hash");
        let hash = protocol_block_hash(&block.header, "testnet").expect("header hash");
        let response = NetworkMessage::Headers {
            chain_id: "testnet".into(),
            headers: vec![HeaderInventory {
                hash: hash.clone(),
                header: block.header.clone(),
            }],
            request_id: Some("selected-segment-9".into()),
            requested_peer_id: Some("requesting-peer".into()),
        };
        let wire = serde_json::to_vec(&response).expect("serialize addressed Headers");
        dispatch_network_message("testnet", &wire, Some("selected-peer"), &inner, &inbound_tx);
        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Headers {
                peer_id: Some(peer),
                request_id: Some(request_id),
                headers,
            }) if peer == "selected-peer"
                && request_id == "selected-segment-9"
                && headers.len() == 1
                && headers[0].hash == hash
        ));

        let wrong_target = NetworkMessage::Headers {
            chain_id: "testnet".into(),
            headers: vec![HeaderInventory {
                hash: hash.clone(),
                header: block.header.clone(),
            }],
            request_id: Some("selected-segment-9".into()),
            requested_peer_id: Some("other-peer".into()),
        };
        let wire = serde_json::to_vec(&wrong_target).expect("serialize wrong-target Headers");
        dispatch_network_message("testnet", &wire, Some("selected-peer"), &inner, &inbound_tx);
        assert!(inbound_rx.try_recv().is_err());
    }

    #[test]
    fn get_block_message_roundtrip() {
        let msg = NetworkMessage::GetBlock {
            chain_id: "testnet".into(),
            hash: "h-request".into(),
            request_id: None,
            requesting_peer_id: None,
            requested_peer_id: None,
            request_kind: Some("generic".into()),
        };
        let bytes = serde_json::to_vec(&msg).expect("serialize get_block message");
        let decoded: NetworkMessage =
            serde_json::from_slice(&bytes).expect("deserialize get_block message");
        match decoded {
            NetworkMessage::GetBlock {
                chain_id,
                hash,
                request_id: _,
                requesting_peer_id: _,
                requested_peer_id: _,
                request_kind: _,
            } => {
                assert_eq!(chain_id, "testnet");
                assert_eq!(hash, "h-request");
            }
            _ => panic!("unexpected variant"),
        }
    }

    #[test]
    fn same_block_from_two_peers_is_accepted_once() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let block = sample_block("dedupe-block");
        let wire = serde_json::to_vec(&NetworkMessage::NewBlock {
            chain_id: "testnet".into(),
            block: block.clone(),
        })
        .expect("serialize block");

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        dispatch_network_message("testnet", &wire, Some("peer-b"), &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block {
                peer_id: Some(peer),
                block: received,
            }) if peer == "peer-a" && received.hash == block.hash
        ));
        assert!(inbound_rx.try_recv().is_err());
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_duplicates_suppressed, 1);
        let entry = guard.inbound_seen_cache.get("block:dedupe-block").unwrap();
        assert_eq!(entry.block_hash.as_deref(), Some("dedupe-block"));
        assert_eq!(entry.peer_source.as_deref(), Some("peer-a"));
    }

    #[test]
    fn block_refused_by_a_full_inbound_queue_is_not_recorded_as_seen() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        inner.lock().unwrap().inbound_queue_account = Some(Arc::clone(inbound_tx.account()));
        for i in 0..MAX_INBOUND_QUEUED_EVENTS {
            inbound_tx
                .send(InboundEvent::BlockAnnouncement {
                    hash: format!("filler-{i}"),
                })
                .unwrap();
        }
        let block = sample_block("queue-full-block");
        let wire = serde_json::to_vec(&NetworkMessage::NewBlock {
            chain_id: "testnet".into(),
            block: block.clone(),
        })
        .unwrap();

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        {
            let guard = inner.lock().unwrap();
            assert_eq!(
                guard.last_drop_reason.as_deref(),
                Some("inbound_queue_full")
            );
            assert!(!guard
                .inbound_seen_cache
                .contains_key("block:queue-full-block"));
            assert_eq!(guard.inbound_unique_block_window_count, 0);
            assert_eq!(inbound_tx.account().status().shed_events_total, 1);
        }

        // Once the node drains the queue, a later copy is delivered.
        while inbound_rx.try_recv().is_ok() {}
        dispatch_network_message("testnet", &wire, Some("peer-b"), &inner, &inbound_tx);
        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block { block: received, .. }) if received.hash == block.hash
        ));
        let status = inbound_tx.account().status();
        assert_eq!((status.queued_events, status.queued_weight), (0, 0));
    }

    #[test]
    fn oversized_non_block_message_is_refused_before_decoding_and_scored() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        // Not valid JSON past the tag: it would fail to decode, so a
        // decode-failure count of 0 shows the bytes were never decoded.
        let mut wire = br#"{"type":"GetTips""#.to_vec();
        wire.resize(MAX_NON_BLOCK_MESSAGE_BYTES + 1, b'x');

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);

        assert!(inbound_rx.try_recv().is_err());
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_oversized_rejected_total, 1);
        assert_eq!(guard.inbound_decode_failed, 0);
        assert_eq!(
            guard.last_drop_reason.as_deref(),
            Some("oversized_for_message_kind")
        );
        assert!(guard.peer_book.contains_key("peer-a"));
    }

    /// Pin the budget window so a wall-clock second boundary during the test
    /// cannot reset it: `now - u64::MAX` saturates to 0.
    fn pin_unique_block_window(inner: &Arc<Mutex<InnerState>>, used: usize) {
        let mut guard = inner.lock().unwrap();
        guard.inbound_unique_block_window_started_unix = u64::MAX;
        guard.inbound_unique_block_window_count = used;
    }

    fn new_block_wire(block: &Block) -> Vec<u8> {
        serde_json::to_vec(&NetworkMessage::NewBlock {
            chain_id: "testnet".into(),
            block: block.clone(),
        })
        .expect("serialize block")
    }

    fn relay_verdict_for(
        inner: &Arc<Mutex<InnerState>>,
        inbound_tx: &InboundSender,
        wire: &[u8],
        peer: &str,
    ) -> gossipsub::MessageAcceptance {
        let marks = GossipDispatchMarks::take(inner);
        dispatch_network_message("testnet", wire, Some(peer), inner, inbound_tx);
        marks.relay_verdict(inner)
    }

    fn accepted(verdict: gossipsub::MessageAcceptance) -> bool {
        matches!(verdict, gossipsub::MessageAcceptance::Accept)
    }

    fn get_block_wire(hash: &str, request_id: Option<&str>, to: Option<&str>) -> Vec<u8> {
        serde_json::to_vec(&NetworkMessage::GetBlock {
            chain_id: "testnet".into(),
            hash: hash.into(),
            request_id: request_id.map(str::to_string),
            requesting_peer_id: None,
            requested_peer_id: to.map(str::to_string),
            request_kind: Some("generic".into()),
        })
        .expect("serialize get block")
    }

    /// A block whose hash and transaction bodies are bound to its content.
    fn bound_block(tag: u64, transactions: Vec<Transaction>) -> Block {
        let header = pulsedag_core::types::BlockHeader {
            version: 1,
            parents: vec!["11".repeat(32)],
            timestamp: 1_700_000_000 + tag,
            difficulty: 1,
            nonce: tag,
            merkle_root: compute_merkle_root(&transactions),
            state_root: "22".repeat(32),
            blue_score: 1,
            height: 1,
        };
        Block {
            hash: protocol_block_hash(&header, "testnet").expect("protocol hash"),
            header,
            transactions,
        }
    }

    fn bound_tx(fee: u64) -> Transaction {
        let mut tx = sample_tx("");
        tx.fee = fee;
        tx.txid = compute_txid(&tx);
        tx
    }

    fn block_data_wire(block: &Block, request_id: Option<&str>) -> Vec<u8> {
        serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(block.clone()),
            request_id: request_id.map(str::to_string),
            request_hash: Some(block.hash.clone()),
        })
        .expect("serialize block data")
    }

    #[test]
    fn gossipsub_holds_messages_until_dispatch_reports_them() {
        assert!(pulsedag_gossipsub_config().validate_messages());
    }

    #[test]
    fn gossip_relay_forwards_kept_blocks_and_withholds_shed_ones() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        pin_unique_block_window(&inner, 0);
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        inner.lock().unwrap().last_drop_reason = Some("older".into());

        let kept = new_block_wire(&sample_block("relay-kept"));
        assert!(accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &kept,
            "peer-a"
        )));
        assert!(inbound_rx.try_recv().is_ok());
        // Telemetry keeps the last real drop reason across a kept message.
        assert_eq!(
            inner.lock().unwrap().last_drop_reason.as_deref(),
            Some("older")
        );

        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        let shed = new_block_wire(&sample_block("relay-shed"));
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &shed,
            "peer-a"
        )));
        assert!(inbound_rx.try_recv().is_err());
        assert_eq!(
            inner.lock().unwrap().last_drop_reason.as_deref(),
            Some("inbound_unique_block_budget_exhausted")
        );
        // Undecodable input is dropped and never forwarded either.
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            b"not json",
            "peer-a"
        )));
        assert_eq!(inner.lock().unwrap().gossip_relay_withheld_total, 2);
    }

    fn plain_tx(txid: &str) -> Transaction {
        Transaction {
            txid: txid.into(),
            version: 1,
            inputs: vec![],
            outputs: vec![],
            fee: 10,
            nonce: 1,
        }
    }

    fn new_tx_wire(txid: &str) -> Vec<u8> {
        serde_json::to_vec(&NetworkMessage::NewTransaction {
            chain_id: "testnet".into(),
            transaction: plain_tx(txid),
        })
        .expect("serialize tx")
    }

    #[test]
    fn a_drop_recorded_by_another_task_does_not_withhold_a_kept_message() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        pin_unique_block_window(&inner, 0);
        let (inbound_tx, _inbound_rx) = crate::inbound_channel();
        let marks = GossipDispatchMarks::take(&inner);
        dispatch_network_message(
            "testnet",
            &new_block_wire(&sample_block("kept-while-broadcasting")),
            Some("peer-a"),
            &inner,
            &inbound_tx,
        );
        // An outbound broadcast on another thread records its own drop while
        // this message is between dispatch and verdict (Codex review).
        let other = Arc::clone(&inner);
        std::thread::spawn(move || {
            note_drop_reason(
                &mut other.lock().unwrap(),
                "duplicate_block_outbound".into(),
            );
        })
        .join()
        .unwrap();
        assert!(accepted(marks.relay_verdict(&inner)));
    }

    #[test]
    fn a_message_refused_at_a_full_inbound_queue_is_not_forwarded() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, _inbound_rx) = crate::inbound_channel();
        let kept = new_tx_wire("tx-kept");
        assert!(accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &kept,
            "peer-a"
        )));
        let mut filled = 0;
        while inbound_tx
            .send(InboundEvent::Transaction(plain_tx(&format!(
                "fill-{filled}"
            ))))
            .is_ok()
        {
            filled += 1;
            assert!(filled < 1_000_000, "inbound queue never filled");
        }
        let shed = new_tx_wire("tx-shed");
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &shed,
            "peer-a"
        )));
    }

    #[test]
    fn a_dropped_answer_to_a_transit_request_is_forwarded_once() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        inner.lock().unwrap().peer_id = "victim".into();
        let (inbound_tx, _inbound_rx) = crate::inbound_channel();

        // n1 asks the holder for P; the request crosses this node.
        let parent = bound_block(1, vec![bound_tx(3)]);
        let request = get_block_wire(&parent.hash, Some("req-1"), Some("holder"));
        assert!(accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &request,
            "n1"
        )));

        // Saturated: this node sheds blocks, and the answer is not its own.
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        // A forged body with genuine transaction IDs passes the shape check
        // but must not use up the single answer.
        let mut forged = parent.clone();
        forged.transactions[0].fee += 1;
        let forged = block_data_wire(&forged, Some("req-1"));
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &forged,
            "holder"
        )));
        // Another genuine block for the same request ID cannot use it either.
        let other = block_data_wire(&bound_block(2, vec![]), Some("req-1"));
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &other,
            "holder"
        )));
        // Nor can answers the requester would reject: from another responder,
        // or without the requested hash in the envelope.
        let wrong_responder = block_data_wire(&parent, Some("req-1"));
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &wrong_responder,
            "intruder"
        )));
        let no_request_hash = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(parent.clone()),
            request_id: Some("req-1".into()),
            request_hash: None,
        })
        .expect("serialize block data");
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &no_request_hash,
            "holder"
        )));

        let answer = block_data_wire(&parent, Some("req-1"));
        assert!(accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &answer,
            "holder"
        )));
        assert_eq!(
            inner.lock().unwrap().last_drop_reason.as_deref(),
            Some("uncorrelated_block_data_response")
        );
        // One answer per request: a later copy is withheld.
        let copy = block_data_wire(&parent, Some("req-1"));
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &copy,
            "peer-b"
        )));
        // An answer to a request nobody sent through here is withheld.
        let stray = block_data_wire(&bound_block(3, vec![]), Some("never-seen"));
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &stray,
            "holder"
        )));
        let guard = inner.lock().unwrap();
        assert_eq!(guard.gossip_relay_transit_answers_forwarded_total, 1);
        assert_eq!(guard.gossip_relay_withheld_total, 6);
    }

    #[test]
    fn an_answer_for_a_block_this_node_already_has_is_forwarded_once() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        inner.lock().unwrap().peer_id = "relay".into();
        pin_unique_block_window(&inner, 0);
        let (inbound_tx, _inbound_rx) = crate::inbound_channel();

        let wanted = bound_block(6, vec![bound_tx(7)]);
        let announced = new_block_wire(&wanted);
        assert!(accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &announced,
            "peer-a"
        )));
        let request = get_block_wire(&wanted.hash, None, None);
        assert!(accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &request,
            "n1"
        )));

        let answer = block_data_wire(&wanted, None);
        assert!(accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &answer,
            "holder"
        )));
        assert_eq!(
            inner.lock().unwrap().last_drop_reason.as_deref(),
            Some("duplicate_block_data")
        );
        let copy = block_data_wire(&wanted, None);
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &copy,
            "peer-b"
        )));
    }

    #[test]
    fn a_shed_answer_to_a_broadcast_request_is_forwarded_once() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        inner.lock().unwrap().peer_id = "victim".into();
        let (inbound_tx, _inbound_rx) = crate::inbound_channel();

        let wanted = bound_block(4, vec![bound_tx(5)]);
        let request = get_block_wire(&wanted.hash, None, None);
        assert!(accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &request,
            "n1"
        )));

        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        let mut forged = wanted.clone();
        forged.transactions[0].fee += 1;
        let forged = block_data_wire(&forged, None);
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &forged,
            "peer-x"
        )));

        let answer = block_data_wire(&wanted, None);
        assert!(accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &answer,
            "holder"
        )));
        assert_eq!(
            inner.lock().unwrap().last_drop_reason.as_deref(),
            Some("inbound_unique_block_budget_exhausted")
        );
        // A later copy, and unrequested generic BlockData, are withheld.
        let copy = block_data_wire(&wanted, None);
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &copy,
            "peer-b"
        )));
        let unrequested = block_data_wire(&bound_block(5, vec![]), None);
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &unrequested,
            "peer-b"
        )));
    }

    #[test]
    fn a_request_addressed_to_this_node_opens_no_transit_answer() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        inner.lock().unwrap().peer_id = "victim".into();
        let (inbound_tx, _inbound_rx) = crate::inbound_channel();
        let mine = bound_block(6, vec![]);
        let request = get_block_wire(&mine.hash, Some("req-mine"), Some("victim"));
        assert!(accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &request,
            "n1"
        )));
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        let answer = block_data_wire(&mine, Some("req-mine"));
        assert!(!accepted(relay_verdict_for(
            &inner,
            &inbound_tx,
            &answer,
            "holder"
        )));
    }

    #[test]
    fn unique_block_budget_caps_trivial_difficulty_flood_across_peers() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        pin_unique_block_window(&inner, 0);
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let extra = 5;
        for i in 0..INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW + extra {
            // Distinct blocks declaring a trivial difficulty: P2P cannot tell
            // them from valid ones, which is the flood the budget exists for.
            let block = sample_block(&format!("flood-{i}"));
            let peer = format!("sybil-{}", i % 16);
            dispatch_network_message(
                "testnet",
                &new_block_wire(&block),
                Some(peer.as_str()),
                &inner,
                &inbound_tx,
            );
        }

        let mut delivered = 0;
        while let Ok(event) = inbound_rx.try_recv() {
            assert!(matches!(event, InboundEvent::Block { .. }));
            delivered += 1;
        }
        assert_eq!(delivered, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_unique_block_budget_shed_total, extra as u64);
        assert_eq!(
            guard.last_drop_reason.as_deref(),
            Some("inbound_unique_block_budget_exhausted")
        );
        let shed_id = format!("block:flood-{INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW}");
        assert!(
            !guard.inbound_seen_cache.contains_key(&shed_id),
            "a shed block must stay unseen so it can be delivered later"
        );
    }

    /// Regression: an earlier revision of this change prechecked PoW in P2P
    /// with the legacy v1 adapter. Activated v2 uses a different adapter
    /// (chain id in the preimage), so valid v2 blocks were dropped before
    /// reaching core. P2P must not judge work at all.
    #[test]
    fn valid_activated_v2_block_is_queued_when_legacy_pow_would_reject_it() {
        let chain_id = "pulsedag-private-v2.4.0";
        let mut header = sample_block("unused").header;
        header.version = BLOCK_HEADER_VERSION_V2;
        header.parents = vec!["11".repeat(32)];
        header.difficulty = 8;
        let v2_meets = |header: &pulsedag_core::types::BlockHeader| {
            pulsedag_core::canonical_pow_v2_adapter()
                .evaluate_header(header, chain_id)
                .expect("v2 pow evaluation")
                .comparison
                == pulsedag_core::PowTargetComparison::MeetsTarget
        };
        header.nonce = (0..20_000u64)
            .find(|nonce| {
                header.nonce = *nonce;
                v2_meets(&header) && !pulsedag_core::pow_validation_result(&header).accepted
            })
            .expect("a nonce valid under v2 PoW and rejected by legacy v1 PoW");
        let block = Block {
            hash: compute_block_hash_v2(&header, chain_id).expect("v2 block hash"),
            header,
            transactions: vec![],
        };
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let wire = serde_json::to_vec(&NetworkMessage::NewBlock {
            chain_id: chain_id.into(),
            block: block.clone(),
        })
        .expect("serialize v2 block");

        dispatch_network_message(chain_id, &wire, Some("peer-a"), &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block { block: received, .. }) if received.hash == block.hash
        ));
        assert_eq!(inner.lock().unwrap().invalid_blocks_received, 0);
    }

    #[test]
    fn gossipsub_requires_signed_authored_messages() {
        assert!(matches!(
            pulsedag_gossipsub_config().validation_mode(),
            ValidationMode::Strict
        ));
    }

    #[test]
    fn gossipsub_message_limit_holds_any_consensus_valid_block() {
        let config = pulsedag_gossipsub_config();
        assert_eq!(config.max_transmit_size(), MAX_GOSSIP_MESSAGE_BYTES);
    }

    #[test]
    fn unique_block_budget_does_not_spend_on_duplicates() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        pin_unique_block_window(&inner, 0);
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let block = sample_block("budget-dup");
        let wire = new_block_wire(&block);

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        dispatch_network_message("testnet", &wire, Some("peer-b"), &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block { .. })
        ));
        assert!(inbound_rx.try_recv().is_err());
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_duplicates_suppressed, 1);
        assert_eq!(guard.inbound_unique_block_budget_shed_total, 0);
    }

    #[test]
    fn shed_block_is_delivered_after_window_reset() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let wire = new_block_wire(&sample_block("budget-retry"));

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        assert!(inbound_rx.try_recv().is_err());

        // A window that started at the epoch has expired: the next admission
        // resets it.
        inner
            .lock()
            .unwrap()
            .inbound_unique_block_window_started_unix = 0;
        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block { .. })
        ));
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_unique_block_budget_shed_total, 1);
        assert_eq!(guard.inbound_unique_block_window_count, 1);
        assert_eq!(guard.inbound_duplicates_suppressed, 0);
    }

    #[test]
    fn correlated_response_refused_by_a_full_queue_leaves_its_request_open() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        inner.lock().unwrap().outstanding_getblock_requests.insert(
            "req-full".into(),
            OutstandingGetBlockRequest {
                request_id: "req-full".into(),
                target_peer_id: "peer-a".into(),
                block_hash: "full-queue-block".into(),
                completed: false,
            },
        );
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        inner.lock().unwrap().inbound_queue_account = Some(Arc::clone(inbound_tx.account()));
        for i in 0..MAX_INBOUND_QUEUED_EVENTS {
            inbound_tx
                .send(InboundEvent::BlockAnnouncement {
                    hash: format!("filler-{i}"),
                })
                .unwrap();
        }
        let wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(sample_block("full-queue-block")),
            request_id: Some("req-full".into()),
            request_hash: Some("full-queue-block".into()),
        })
        .expect("serialize block data");

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        assert!(!inner.lock().unwrap().outstanding_getblock_requests["req-full"].completed);

        while inbound_rx.try_recv().is_ok() {}
        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block { .. })
        ));
        let guard = inner.lock().unwrap();
        assert!(guard.outstanding_getblock_requests["req-full"].completed);
        assert_eq!(guard.getblock_responses_correlated_total, 1);
        assert_eq!(guard.duplicate_correlated_response_total, 0);
    }

    #[test]
    fn inventory_refused_by_a_full_queue_stays_requestable() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        inner.lock().unwrap().inbound_queue_account = Some(Arc::clone(inbound_tx.account()));
        for i in 0..MAX_INBOUND_QUEUED_EVENTS {
            inbound_tx
                .send(InboundEvent::BlockAnnouncement {
                    hash: format!("filler-{i}"),
                })
                .unwrap();
        }
        let hash = "ab".repeat(32);
        let wire = serde_json::to_vec(&NetworkMessage::InvBlock {
            chain_id: "testnet".into(),
            hashes: vec![hash.clone()],
        })
        .expect("serialize inv");

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        {
            let guard = inner.lock().unwrap();
            assert!(!guard.known_block_hashes.contains(&hash));
            assert_eq!(guard.inv_hashes_requested, 0);
        }

        while inbound_rx.try_recv().is_ok() {}
        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        match inbound_rx.try_recv() {
            Ok(InboundEvent::BlockInventory { hashes }) => assert_eq!(hashes, vec![hash.clone()]),
            other => panic!("expected the inventory once the queue drained, got {other:?}"),
        }
        let guard = inner.lock().unwrap();
        assert!(guard.known_block_hashes.contains(&hash));
        assert_eq!(guard.inv_hashes_requested, 1);
    }

    #[test]
    fn correlated_recovery_response_is_delivered_under_saturation_once() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        inner.lock().unwrap().outstanding_getblock_requests.insert(
            "req-recover".into(),
            OutstandingGetBlockRequest {
                request_id: "req-recover".into(),
                target_peer_id: "peer-a".into(),
                block_hash: "recover-block".into(),
                completed: false,
            },
        );
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(sample_block("recover-block")),
            request_id: Some("req-recover".into()),
            request_hash: Some("recover-block".into()),
        })
        .expect("serialize block data");

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block { .. })
        ));

        // Replaying the same response must not complete the request twice.
        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        assert!(inbound_rx.try_recv().is_err());

        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_unique_block_budget_shed_total, 0);
        assert_eq!(guard.getblock_responses_correlated_total, 1);
        assert_eq!(guard.duplicate_correlated_response_total, 1);
        assert!(guard.outstanding_getblock_requests["req-recover"].completed);
    }

    fn insert_outstanding_request(inner: &Arc<Mutex<InnerState>>, request_id: &str, hash: &str) {
        inner.lock().unwrap().outstanding_getblock_requests.insert(
            request_id.into(),
            OutstandingGetBlockRequest {
                request_id: request_id.into(),
                target_peer_id: "peer-a".into(),
                block_hash: hash.into(),
                completed: false,
            },
        );
    }

    fn correlated_block_data_wire(block: &Block, request_id: &str) -> Vec<u8> {
        serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(block.clone()),
            request_id: Some(request_id.into()),
            request_hash: Some(block.hash.clone()),
        })
        .expect("serialize block data")
    }

    /// Production dispatch runs on one runtime task, but the seen check and
    /// the completion commit take separate lock acquisitions, so this pins
    /// the outcome under real interleaving. A race needs two threads inside
    /// the window at once, so the test repeats many rounds from a barrier.
    #[test]
    fn concurrent_duplicate_arrivals_are_delivered_once() {
        const THREADS: usize = 16;
        let gossip = new_block_wire(&sample_block("race-gossip"));
        let response = correlated_block_data_wire(&sample_block("race-response"), "req-race");
        for round in 0..64 {
            let inner = Arc::new(Mutex::new(InnerState::default()));
            pin_unique_block_window(&inner, 0);
            insert_outstanding_request(&inner, "req-race", "race-response");
            let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
            let barrier = std::sync::Barrier::new(THREADS);

            std::thread::scope(|scope| {
                for i in 0..THREADS {
                    let (inner, inbound_tx, barrier) = (&inner, &inbound_tx, &barrier);
                    let wire = if i % 2 == 0 { &gossip } else { &response };
                    scope.spawn(move || {
                        barrier.wait();
                        dispatch_network_message(
                            "testnet",
                            wire,
                            Some("peer-a"),
                            inner,
                            inbound_tx,
                        );
                    });
                }
            });

            let mut hashes = Vec::new();
            while let Ok(InboundEvent::Block { block, .. }) = inbound_rx.try_recv() {
                hashes.push(block.hash);
            }
            hashes.sort();
            assert_eq!(
                hashes,
                vec!["race-gossip", "race-response"],
                "round {round}"
            );
            let guard = inner.lock().unwrap();
            assert_eq!(
                guard.getblock_responses_correlated_total, 1,
                "round {round}"
            );
            assert_eq!(
                guard.duplicate_correlated_response_total,
                (THREADS / 2 - 1) as u64,
                "round {round}"
            );
        }
    }

    fn generic_block_data_wire(block: &Block) -> Vec<u8> {
        serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(block.clone()),
            request_id: None,
            request_hash: Some(block.hash.clone()),
        })
        .expect("serialize generic block data")
    }

    /// A v1 block whose hash and merkle root are canonical digests of its own
    /// content, so validate_inbound_block_shape binds both, unlike the
    /// sample_block identifiers.
    fn canonical_block(nonce: u64) -> Block {
        let mut header = sample_block("unused").header;
        header.version = BLOCK_HEADER_VERSION_V1;
        header.parents = vec!["22".repeat(32)];
        header.nonce = nonce;
        header.merkle_root = compute_merkle_root(&[]);
        Block {
            hash: compute_block_hash(&header),
            header,
            transactions: vec![],
        }
    }

    fn test_handle(
        inner: &Arc<Mutex<InnerState>>,
    ) -> (Libp2pHandle, mpsc::UnboundedReceiver<OutboundMessage>) {
        let (outbound_tx, outbound_rx) = mpsc::unbounded_channel::<OutboundMessage>();
        (
            Libp2pHandle {
                inner: inner.clone(),
                outbound_tx,
            },
            outbound_rx,
        )
    }

    fn dispatch_generic(inner: &Arc<Mutex<InnerState>>, block: &Block) -> Option<Block> {
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        dispatch_network_message(
            "testnet",
            &generic_block_data_wire(block),
            Some("peer-a"),
            inner,
            &inbound_tx,
        );
        match inbound_rx.try_recv() {
            Ok(InboundEvent::Block { block, .. }) => Some(block),
            _ => None,
        }
    }

    #[test]
    fn claim_only_generic_requests_never_register_or_refresh() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, mut outbound_rx) = test_handle(&inner);
        let announced = canonical_block(30);
        let needed = canonical_block(31);

        // A request justified only by a peer's claim is sent but not
        // registered, so its answer stays budgeted.
        handle.request_block(&announced.hash).expect("send");
        assert!(matches!(
            outbound_rx.try_recv(),
            Ok(OutboundMessage::GetBlock(hash)) if hash == announced.hash
        ));
        assert!(!inner
            .lock()
            .unwrap()
            .generic_getblock_registrations
            .contains_key(&announced.hash));
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        assert!(dispatch_generic(&inner, &announced).is_none());

        // An unregistered retry of a dependency request inherits its
        // registration without refreshing it.
        handle
            .request_block_for_dependency(&needed.hash)
            .expect("send");
        let registered_at = requested_at(&inner, &needed.hash).expect("registered");
        inner
            .lock()
            .unwrap()
            .generic_getblock_registrations
            .insert(needed.hash.clone(), registration_at(registered_at - 30));
        handle.request_block(&needed.hash).expect("retry");
        assert_eq!(requested_at(&inner, &needed.hash), Some(registered_at - 30));
        assert!(dispatch_generic(&inner, &needed).is_some());
    }

    #[test]
    fn released_generic_request_no_longer_bypasses_budget() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, _outbound_rx) = test_handle(&inner);
        let block = canonical_block(32);
        let id = handle
            .request_block_for_dependency(&block.hash)
            .expect("send")
            .expect("registered");
        // A wrong id, a repeated release or an unknown hash is a no-op.
        handle
            .release_generic_getblock(&block.hash, id + 1)
            .expect("release");
        assert!(requested_at(&inner, &block.hash).is_some());
        handle
            .release_generic_getblock(&block.hash, id)
            .expect("release");
        handle
            .release_generic_getblock(&block.hash, id)
            .expect("release");
        handle
            .release_generic_getblock(&canonical_hash(999), id)
            .expect("release");
        {
            let guard = inner.lock().unwrap();
            assert!(guard.generic_getblock_registrations.is_empty());
            assert_eq!(guard.generic_getblock_released_total, 1);
        }
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        assert!(dispatch_generic(&inner, &block).is_none());
    }

    #[test]
    fn ended_dependency_release_follows_registration_ownership() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, _outbound_rx) = test_handle(&inner);
        let block = canonical_block(34);

        // dependency -> terminal -> claim-only reopen: the reopen does not
        // own a registration, so releasing the ended one removes it and the
        // claim-only answer stays budgeted.
        let ended = handle
            .request_block_for_dependency(&block.hash)
            .expect("send")
            .expect("registered");
        handle
            .request_block(&block.hash)
            .expect("claim-only reopen");
        handle
            .release_generic_getblock(&block.hash, ended)
            .expect("release");
        assert!(requested_at(&inner, &block.hash).is_none());
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        assert!(dispatch_generic(&inner, &block).is_none());

        // dependency -> terminal -> new dependency: the stale release keeps
        // the new registration, whose own release then removes it.
        let ended = handle
            .request_block_for_dependency(&block.hash)
            .expect("send")
            .expect("registered");
        let reopened = handle
            .request_block_for_dependency(&block.hash)
            .expect("send")
            .expect("registered");
        assert_ne!(ended, reopened);
        handle
            .release_generic_getblock(&block.hash, ended)
            .expect("stale release");
        assert_eq!(
            registration_of(&inner, &block.hash).map(|r| r.id),
            Some(reopened)
        );
        assert!(
            dispatch_generic(&inner, &block).is_some(),
            "reopened request keeps the exemption"
        );

        // A failed new dependency send restores the ended registration, and
        // the ended release still removes it.
        let other = canonical_block(35);
        let ended = handle
            .request_block_for_dependency(&other.hash)
            .expect("send")
            .expect("registered");
        let closed = closed_handle(&inner);
        assert!(closed.request_block_for_dependency(&other.hash).is_err());
        assert_eq!(
            registration_of(&inner, &other.hash).map(|r| r.id),
            Some(ended)
        );
        handle
            .release_generic_getblock(&other.hash, ended)
            .expect("release");
        assert!(requested_at(&inner, &other.hash).is_none());
    }

    fn telemetry(handle: &Libp2pHandle) -> (u64, u64, u64, u64, u64) {
        let status = handle.status().expect("status");
        (
            status.generic_getblock_registrations_committed_total,
            status.generic_getblock_registrations_consumed_total,
            status.generic_getblock_exempt_saturated_deliveries_total,
            status.generic_getblock_released_total,
            status.generic_getblock_registrations_held,
        )
    }

    #[test]
    fn generic_getblock_registration_telemetry_tracks_lifecycle() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, _outbound_rx) = test_handle(&inner);
        assert_eq!(telemetry(&handle), (0, 0, 0, 0, 0));

        let answered = canonical_block(40);
        let released = canonical_block(41);
        handle
            .request_block(&canonical_hash(42))
            .expect("claim-only");
        handle
            .request_block_for_dependency(&answered.hash)
            .expect("send");
        let id = handle
            .request_block_for_dependency(&released.hash)
            .expect("send")
            .expect("registered");
        // Claim-only requests are not registrations.
        assert_eq!(telemetry(&handle), (2, 0, 0, 0, 2));

        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        assert!(dispatch_generic(&inner, &answered).is_some());
        assert_eq!(telemetry(&handle), (2, 1, 1, 0, 1));

        handle
            .release_generic_getblock(&released.hash, id)
            .expect("release");
        assert_eq!(telemetry(&handle), (2, 1, 1, 1, 0));
    }

    #[test]
    fn committed_registrations_exclude_failed_sends() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, _outbound_rx) = test_handle(&inner);
        let refreshed = canonical_block(43);
        handle
            .request_block_for_dependency(&refreshed.hash)
            .expect("send");
        let closed = closed_handle(&inner);
        // Failed refresh of a held registration, and failed new registration.
        assert!(closed
            .request_block_for_dependency(&refreshed.hash)
            .is_err());
        assert!(closed
            .request_block_for_dependency(&canonical_block(44).hash)
            .is_err());
        let (committed, _, _, _, held) = telemetry(&handle);
        assert_eq!((committed, held), (1, 1));
        // The id allocator still moved: ids stay monotonic across failures.
        assert!(inner.lock().unwrap().generic_getblock_next_registration_id >= 3);
    }

    #[test]
    fn saturated_exempt_delivery_counts_only_delivered_nonduplicate_answers_under_exhaustion() {
        // Unsaturated: consumed, delivered, but the budget alone would have
        // admitted it, so it is not a saturated exempt delivery.
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, _outbound_rx) = test_handle(&inner);
        let block = canonical_block(45);
        handle
            .request_block_for_dependency(&block.hash)
            .expect("send");
        pin_unique_block_window(&inner, 0);
        assert!(dispatch_generic(&inner, &block).is_some());
        assert_eq!(telemetry(&handle).1, 1);
        assert_eq!(telemetry(&handle).2, 0);

        // Saturated and delivered: counted once.
        let block = canonical_block(46);
        handle
            .request_block_for_dependency(&block.hash)
            .expect("send");
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        let used_before = inner.lock().unwrap().inbound_unique_block_window_count;
        assert!(dispatch_generic(&inner, &block).is_some());
        assert_eq!(telemetry(&handle).2, 1);
        // Observing did not change the budget.
        assert_eq!(
            inner.lock().unwrap().inbound_unique_block_window_count,
            used_before
        );

        // Saturated duplicate: the registration is consumed, but the answer
        // is suppressed as a duplicate, so it is not a delivery.
        let block = canonical_block(47);
        assert!(
            dispatch_generic(&inner, &block).is_none(),
            "shed: not requested"
        );
        handle
            .request_block_for_dependency(&block.hash)
            .expect("send");
        {
            let mut guard = inner.lock().unwrap();
            let id = message_id_for_block(&block);
            assert!(mark_inbound_block_seen(
                &mut guard,
                id,
                block.hash.clone(),
                None,
                now_unix()
            ));
        }
        assert!(dispatch_generic(&inner, &block).is_none());
        assert_eq!(telemetry(&handle).1, 3);
        assert_eq!(telemetry(&handle).2, 1);

        // Saturated but the node's inbound channel is closed: not delivered.
        let block = canonical_block(48);
        handle
            .request_block_for_dependency(&block.hash)
            .expect("send");
        let (inbound_tx, inbound_rx) = crate::inbound_channel();
        drop(inbound_rx);
        dispatch_network_message(
            "testnet",
            &generic_block_data_wire(&block),
            Some("peer-a"),
            &inner,
            &inbound_tx,
        );
        assert_eq!(telemetry(&handle).1, 4);
        assert_eq!(telemetry(&handle).2, 1);
    }

    #[test]
    fn claim_only_request_flood_cannot_occupy_registration_capacity() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, _outbound_rx) = test_handle(&inner);
        for i in 0..(MAX_TRACKED_GENERIC_GETBLOCK_REQUESTS * 2) {
            handle.request_block(&canonical_hash(i)).expect("send");
            // The swarm would drain the outbound queue; model that so the
            // flood is limited by registration, not by queue backpressure.
            let mut guard = inner.lock().unwrap();
            guard.queued_messages = 0;
            guard.queued_block_messages = 0;
        }
        assert!(inner
            .lock()
            .unwrap()
            .generic_getblock_registrations
            .is_empty());
        let needed = canonical_block(33);
        handle
            .request_block_for_dependency(&needed.hash)
            .expect("send");
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
        assert!(dispatch_generic(&inner, &needed).is_some());
    }

    #[test]
    fn requested_generic_getblock_response_bypasses_saturated_budget() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, _outbound_rx) = test_handle(&inner);
        let requested = canonical_block(1);
        handle
            .request_block_for_dependency(&requested.hash)
            .expect("broadcast getblock");
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);

        // The answer to our own broadcast request is admitted under saturation.
        let delivered = dispatch_generic(&inner, &requested).expect("requested answer admitted");
        assert_eq!(delivered.hash, requested.hash);

        // A canonical generic response for a hash we never requested is budgeted.
        assert!(dispatch_generic(&inner, &canonical_block(2)).is_none());

        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_unique_block_budget_shed_total, 1);
        assert!(
            !guard
                .generic_getblock_registrations
                .contains_key(&requested.hash),
            "one answer consumes the request"
        );
    }

    #[test]
    fn requested_generic_exemption_requires_content_bound_to_requested_hash() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, _outbound_rx) = test_handle(&inner);
        let requested = canonical_block(3);
        handle
            .request_block_for_dependency(&requested.hash)
            .expect("broadcast getblock");
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);

        // Requested hash, different header: the hash no longer matches content.
        let mut wrong_header = requested.clone();
        wrong_header.header.timestamp += 1;
        assert!(dispatch_generic(&inner, &wrong_header).is_none());

        // Requested hash, header intact, different body: merkle mismatch.
        let mut wrong_body = requested.clone();
        wrong_body.transactions = vec![Transaction {
            txid: "tx-not-in-merkle-root".into(),
            version: 1,
            inputs: vec![],
            outputs: vec![],
            fee: 10,
            nonce: 1,
        }];
        assert!(dispatch_generic(&inner, &wrong_body).is_none());

        {
            let guard = inner.lock().unwrap();
            assert_eq!(guard.invalid_blocks_received, 2);
            assert_eq!(
                guard.last_drop_reason.as_deref(),
                Some("invalid_block_data_merkle_root_mismatch")
            );
            assert!(
                guard
                    .generic_getblock_registrations
                    .contains_key(&requested.hash),
                "malformed answers must not consume the request"
            );
        }

        // The genuine block for the requested hash still gets through.
        assert!(dispatch_generic(&inner, &requested).is_some());
        assert_eq!(
            inner.lock().unwrap().inbound_unique_block_budget_shed_total,
            0
        );
    }

    fn txid_bound_transaction(version: u32, nonce: u64) -> Transaction {
        let mut tx = Transaction {
            txid: String::new(),
            version,
            inputs: vec![pulsedag_core::types::TxInput {
                previous_output: pulsedag_core::types::OutPoint {
                    txid: "ab".repeat(32),
                    index: 0,
                },
                public_key: "cd".repeat(32),
                signature: "ef".repeat(64),
            }],
            outputs: vec![pulsedag_core::types::TxOutput {
                address: "pulse1recipient".into(),
                amount: 1_000,
            }],
            fee: 10,
            nonce,
        };
        tx.txid = match version {
            TRANSACTION_VERSION_V1 => compute_txid(&tx),
            _ => compute_txid_v2(&tx, "testnet").expect("v2 txid"),
        };
        tx
    }

    /// `canonical_block` with transactions: hash, merkle root and every txid
    /// are bound to the block's content.
    fn canonical_block_with(nonce: u64, transactions: Vec<Transaction>) -> Block {
        let mut header = canonical_block(nonce).header;
        header.merkle_root = compute_merkle_root(&transactions);
        Block {
            hash: compute_block_hash(&header),
            header,
            transactions,
        }
    }

    #[test]
    fn consensus_coinbase_builders_produce_bound_transaction_identities() {
        // The exemption must accept the coinbase identities the existing
        // consensus builders derive, for both legacy transaction versions.
        let v1 = pulsedag_core::mining::build_coinbase_transaction("pulse1miner", 50, 7);
        let v2 = pulsedag_core::mining_v2::build_coinbase_transaction_v2(
            "pulse1miner",
            50,
            7,
            "testnet",
        )
        .expect("v2 coinbase");
        assert_eq!(v1.version, TRANSACTION_VERSION_V1);
        assert_eq!(v2.version, TRANSACTION_VERSION_V2);
        assert!(transaction_body_is_bound(&v1, "testnet"));
        assert!(transaction_body_is_bound(&v2, "testnet"));
        assert!(!transaction_body_is_bound(&v2, "other-chain"));

        let block = canonical_block_with(9, vec![v1, v2]);
        assert!(inbound_block_content_is_bound(&block, "testnet"));
        assert!(!inbound_block_content_is_bound(&block, "other-chain"));
    }

    #[test]
    fn generic_exemption_rejects_root_preserving_duplicate_transactions() {
        let txs = |n: u64| -> Vec<Transaction> {
            (0..n)
                .map(|i| txid_bound_transaction(TRANSACTION_VERSION_V1, 100 + i))
                .collect()
        };
        let three = txs(3);
        let six = txs(6);
        let mut odd_leaf_duplicated = three.clone();
        odd_leaf_duplicated.push(three[2].clone());
        let mut odd_subtree_duplicated = six.clone();
        odd_subtree_duplicated.extend([six[4].clone(), six[5].clone()]);

        for (nonce, genuine, forged_txs) in [
            (20, three, odd_leaf_duplicated),
            (21, six, odd_subtree_duplicated),
        ] {
            let inner = Arc::new(Mutex::new(InnerState::default()));
            let (handle, _outbound_rx) = test_handle(&inner);
            let requested = canonical_block_with(nonce, genuine);
            let mut forged = requested.clone();
            forged.transactions = forged_txs;
            // Every txid is genuine and the tree self-pairs the odd tail, so
            // the root, the header and the hash are all unchanged.
            assert_eq!(
                compute_merkle_root(&forged.transactions),
                requested.header.merkle_root
            );
            assert!(validate_inbound_block_shape(&forged, "testnet").is_ok());

            handle
                .request_block_for_dependency(&requested.hash)
                .expect("broadcast getblock");
            pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);

            assert!(dispatch_generic(&inner, &forged).is_none());
            {
                let guard = inner.lock().unwrap();
                assert_eq!(guard.inbound_unique_block_budget_shed_total, 1);
                assert!(
                    guard
                        .generic_getblock_registrations
                        .contains_key(&requested.hash),
                    "a duplicate-transaction forgery must not consume the request"
                );
                assert!(
                    !inbound_block_recently_seen(
                        &guard,
                        &message_id_for_block(&requested),
                        now_unix()
                    ),
                    "a duplicate-transaction forgery must not mark the hash seen"
                );
            }

            let delivered = dispatch_generic(&inner, &requested).expect("genuine answer admitted");
            assert_eq!(delivered.transactions.len(), requested.transactions.len());
            assert_eq!(
                inner.lock().unwrap().inbound_unique_block_budget_shed_total,
                1
            );
        }
    }

    #[test]
    fn generic_exemption_requires_transaction_bodies_bound_to_their_txids() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, _outbound_rx) = test_handle(&inner);
        let requested = canonical_block_with(
            7,
            vec![
                txid_bound_transaction(TRANSACTION_VERSION_V1, 1),
                txid_bound_transaction(TRANSACTION_VERSION_V2, 2),
            ],
        );
        handle
            .request_block_for_dependency(&requested.hash)
            .expect("broadcast getblock");
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);

        // Each forgery keeps every txid, so the merkle root and block hash
        // still match and the shape check passes; only the bodies differ.
        let mut v1_outputs_changed = requested.clone();
        v1_outputs_changed.transactions[0].outputs[0].amount += 1;
        let mut v2_nonce_changed = requested.clone();
        v2_nonce_changed.transactions[1].nonce += 1;
        // A v2 txid recomputed under another chain id is not this chain's.
        let mut v2_other_chain = requested.clone();
        v2_other_chain.transactions[1].txid =
            compute_txid_v2(&v2_other_chain.transactions[1], "other-chain").unwrap();
        // Unknown transaction versions are never treated as bound.
        let mut unknown_version = requested.clone();
        unknown_version.transactions[0].version = 99;
        for forged in [v1_outputs_changed, v2_nonce_changed, unknown_version] {
            assert_eq!(forged.hash, requested.hash);
            assert!(dispatch_generic(&inner, &forged).is_none());
        }
        let v2_other_chain = canonical_block_with(8, v2_other_chain.transactions);
        handle
            .request_block_for_dependency(&v2_other_chain.hash)
            .expect("broadcast getblock");
        assert!(dispatch_generic(&inner, &v2_other_chain).is_none());

        {
            let guard = inner.lock().unwrap();
            assert_eq!(guard.inbound_unique_block_budget_shed_total, 4);
            assert!(
                guard
                    .generic_getblock_registrations
                    .contains_key(&requested.hash),
                "forged bodies must not consume the request"
            );
            assert!(
                !inbound_block_recently_seen(&guard, &message_id_for_block(&requested), now_unix()),
                "forged bodies must not mark the requested hash seen"
            );
        }

        // The genuine block for the requested hash still bypasses the budget.
        let delivered = dispatch_generic(&inner, &requested).expect("genuine answer admitted");
        assert_eq!(delivered.transactions[0].outputs[0].amount, 1_000);
        assert_eq!(delivered.transactions[1].nonce, 2);
        assert_eq!(
            inner.lock().unwrap().inbound_unique_block_budget_shed_total,
            4
        );
    }

    #[test]
    fn generic_exemption_fails_closed_for_noncanonical_hash_or_merkle_root() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (handle, mut outbound_rx) = test_handle(&inner);

        // A non-canonical hash is still requested, but never registered.
        handle
            .request_block_for_dependency(&"generic-recovery".to_string())
            .expect("broadcast getblock");
        assert!(matches!(
            outbound_rx.try_recv(),
            Ok(OutboundMessage::GetBlock(hash)) if hash == "generic-recovery"
        ));
        assert!(inner
            .lock()
            .unwrap()
            .generic_getblock_registrations
            .is_empty());

        // A canonical hash over a non-canonical merkle root leaves the body
        // unbound, so its answer is not exempt even though it was requested.
        let mut header = canonical_block(5).header;
        header.merkle_root = "mr".into();
        let unbound_body = Block {
            hash: compute_block_hash(&header),
            header,
            transactions: vec![],
        };
        handle
            .request_block_for_dependency(&unbound_body.hash)
            .expect("broadcast getblock");
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);

        assert!(dispatch_generic(&inner, &sample_block("generic-recovery")).is_none());
        assert!(dispatch_generic(&inner, &unbound_body).is_none());
        assert_eq!(
            inner.lock().unwrap().inbound_unique_block_budget_shed_total,
            2
        );
    }

    fn canonical_hash(i: usize) -> String {
        format!("{i:064x}")
    }

    fn closed_handle(inner: &Arc<Mutex<InnerState>>) -> Libp2pHandle {
        let (handle, outbound_rx) = test_handle(inner);
        drop(outbound_rx);
        handle
    }

    fn requested_at(inner: &Arc<Mutex<InnerState>>, hash: &str) -> Option<u64> {
        registration_of(inner, hash).map(|registration| registration.requested_at_unix)
    }

    fn registration_of(
        inner: &Arc<Mutex<InnerState>>,
        hash: &str,
    ) -> Option<GenericGetblockRegistration> {
        inner
            .lock()
            .unwrap()
            .generic_getblock_registrations
            .get(hash)
            .copied()
    }

    fn registration_at(requested_at_unix: u64) -> GenericGetblockRegistration {
        GenericGetblockRegistration {
            requested_at_unix,
            id: 0,
        }
    }

    #[test]
    fn generic_getblock_send_and_registration_commit_or_roll_back_together() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (open, mut outbound_rx) = test_handle(&inner);
        let closed = closed_handle(&inner);
        let h = canonical_hash(1);

        open.enqueue_generic_getblock(&h, 1_000, true)
            .expect("send");
        assert!(matches!(outbound_rx.try_recv(), Ok(OutboundMessage::GetBlock(x)) if x == h));
        assert_eq!(requested_at(&inner, &h), Some(1_000));

        // A failed retry restores the live previous timestamp and the queue
        // accounting, and counts no request.
        assert!(closed.enqueue_generic_getblock(&h, 1_050, true).is_err());
        assert_eq!(requested_at(&inner, &h), Some(1_000));
        {
            let guard = inner.lock().unwrap();
            assert_eq!(guard.queued_messages, 1);
            assert_eq!(guard.queued_block_messages, 1);
            assert_eq!(guard.getblock_requests_sent_total, 1);
        }

        // A failed first request leaves no entry.
        let fresh = canonical_hash(2);
        assert!(closed
            .enqueue_generic_getblock(&fresh, 1_050, true)
            .is_err());
        assert_eq!(requested_at(&inner, &fresh), None);

        // A failed retry never restores an expired previous record.
        let stale = canonical_hash(3);
        inner
            .lock()
            .unwrap()
            .generic_getblock_registrations
            .insert(stale.clone(), registration_at(1_000));
        let later = 1_000 + GENERIC_GETBLOCK_REQUEST_TTL_SECS + 1;
        assert!(closed
            .enqueue_generic_getblock(&stale, later, true)
            .is_err());
        assert_eq!(requested_at(&inner, &stale), None);

        // A non-canonical hash is sent but not registered.
        open.enqueue_generic_getblock(&"generic-recovery".to_string(), 1_000, true)
            .expect("send");
        assert_eq!(requested_at(&inner, "generic-recovery"), None);
    }

    #[test]
    fn failed_generic_getblock_retry_and_answer_leave_no_record_in_either_order() {
        // With registration, send and rollback in one critical section, a
        // retry and an answer for the same hash are serialized; both orders
        // must end with the request consumed.
        for answer_first in [true, false] {
            let inner = Arc::new(Mutex::new(InnerState::default()));
            let (open, _outbound_rx) = test_handle(&inner);
            let closed = closed_handle(&inner);
            let block = canonical_block(20);
            open.request_block_for_dependency(&block.hash)
                .expect("send");
            pin_unique_block_window(&inner, 0);

            if answer_first {
                assert!(dispatch_generic(&inner, &block).is_some());
                assert!(closed.request_block_for_dependency(&block.hash).is_err());
            } else {
                assert!(closed.request_block_for_dependency(&block.hash).is_err());
                assert!(dispatch_generic(&inner, &block).is_some());
            }
            assert_eq!(
                requested_at(&inner, &block.hash),
                None,
                "answer_first={answer_first}"
            );
        }
    }

    #[test]
    fn failed_generic_getblock_never_overfills_the_table() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let closed = closed_handle(&inner);
        let len = |inner: &Arc<Mutex<InnerState>>| {
            inner.lock().unwrap().generic_getblock_registrations.len()
        };
        for i in 0..MAX_TRACKED_GENERIC_GETBLOCK_REQUESTS {
            record_generic_getblock_request(&mut inner.lock().unwrap(), &canonical_hash(i), 1_000);
        }

        // Full table: a new hash is not tracked, and its failure removes nothing.
        let new_hash = canonical_hash(MAX_TRACKED_GENERIC_GETBLOCK_REQUESTS);
        assert!(closed
            .enqueue_generic_getblock(&new_hash, 1_000, true)
            .is_err());
        assert_eq!(len(&inner), MAX_TRACKED_GENERIC_GETBLOCK_REQUESTS);
        assert_eq!(requested_at(&inner, &new_hash), None);

        // Full table: a failed retry of a tracked hash keeps its old timestamp.
        assert!(closed
            .enqueue_generic_getblock(&canonical_hash(0), 1_010, true)
            .is_err());
        assert_eq!(requested_at(&inner, &canonical_hash(0)), Some(1_000));
        assert_eq!(len(&inner), MAX_TRACKED_GENERIC_GETBLOCK_REQUESTS);

        // Everything expired: the retry prunes, then rolls back to nothing.
        let later = 1_000 + GENERIC_GETBLOCK_REQUEST_TTL_SECS + 1;
        assert!(closed
            .enqueue_generic_getblock(&canonical_hash(0), later, true)
            .is_err());
        assert_eq!(len(&inner), 0);
    }

    #[test]
    fn concurrent_generic_getblock_requests_and_answers_keep_invariants() {
        const THREADS: usize = 8;
        const ROUNDS: usize = 200;
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (open, outbound_rx) = test_handle(&inner);
        let closed = closed_handle(&inner);
        let blocks: Vec<Block> = (0..4).map(|n| canonical_block(100 + n)).collect();
        let sent = std::sync::atomic::AtomicU64::new(0);

        std::thread::scope(|scope| {
            for t in 0..THREADS {
                let (open, closed, inner, blocks, sent) = (&open, &closed, &inner, &blocks, &sent);
                scope.spawn(move || {
                    for round in 0..ROUNDS {
                        let block = &blocks[(t + round) % blocks.len()];
                        match (t + round) % 3 {
                            0 => {
                                if open.request_block_for_dependency(&block.hash).is_ok() {
                                    sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                }
                            }
                            1 => assert!(closed.request_block_for_dependency(&block.hash).is_err()),
                            _ => {
                                dispatch_generic(inner, block);
                            }
                        }
                    }
                });
            }
        });

        let guard = inner.lock().unwrap();
        let sent = sent.load(std::sync::atomic::Ordering::Relaxed);
        assert!(guard.generic_getblock_registrations.len() <= blocks.len());
        assert_eq!(guard.getblock_requests_sent_total, sent);
        assert_eq!(guard.queued_block_messages, sent as usize);
        drop(outbound_rx);
    }

    #[test]
    fn expired_generic_getblock_request_no_longer_bypasses_budget() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let expired = canonical_block(4);
        inner.lock().unwrap().generic_getblock_registrations.insert(
            expired.hash.clone(),
            registration_at(now_unix().saturating_sub(GENERIC_GETBLOCK_REQUEST_TTL_SECS + 5)),
        );
        pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);

        assert!(dispatch_generic(&inner, &expired).is_none());
        assert_eq!(
            inner.lock().unwrap().inbound_unique_block_budget_shed_total,
            1
        );
    }

    #[test]
    fn generic_getblock_request_tracking_expires_prunes_and_is_bounded() {
        let ttl = GENERIC_GETBLOCK_REQUEST_TTL_SECS;
        let mut state = InnerState::default();
        record_generic_getblock_request(&mut state, "old", 1_000);
        assert!(generic_getblock_recently_requested(
            &state,
            "old",
            1_000 + ttl
        ));
        assert!(!generic_getblock_recently_requested(
            &state,
            "old",
            1_000 + ttl + 1
        ));
        record_generic_getblock_request(&mut state, "new", 1_000 + ttl + 1);
        assert!(!state.generic_getblock_registrations.contains_key("old"));

        let mut state = InnerState::default();
        for i in 0..MAX_TRACKED_GENERIC_GETBLOCK_REQUESTS {
            record_generic_getblock_request(&mut state, &format!("h{i}"), 5_000);
        }
        record_generic_getblock_request(&mut state, "overflow", 5_000);
        assert!(!state
            .generic_getblock_registrations
            .contains_key("overflow"));
        assert_eq!(
            state.generic_getblock_registrations.len(),
            MAX_TRACKED_GENERIC_GETBLOCK_REQUESTS
        );
        // A known hash is refreshed even when the table is full.
        record_generic_getblock_request(&mut state, "h0", 5_010);
        assert_eq!(
            state.generic_getblock_registrations["h0"].requested_at_unix,
            5_010
        );
    }

    #[test]
    fn unique_block_budget_covers_uncorrelated_block_data() {
        for request_hash in [None, Some("budget-blockdata".to_string())] {
            let inner = Arc::new(Mutex::new(InnerState::default()));
            pin_unique_block_window(&inner, INBOUND_UNIQUE_BLOCK_MAX_PER_WINDOW);
            let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
            let wire = serde_json::to_vec(&NetworkMessage::BlockData {
                chain_id: "testnet".into(),
                block: Some(sample_block("budget-blockdata")),
                request_id: None,
                request_hash: request_hash.clone(),
            })
            .expect("serialize block data");

            dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);

            assert!(
                inbound_rx.try_recv().is_err(),
                "request_hash {request_hash:?} must not bypass the budget"
            );
            let guard = inner.lock().unwrap();
            assert_eq!(guard.inbound_unique_block_budget_shed_total, 1);
        }
    }

    #[test]
    fn forwarded_block_event_uses_authenticated_transport_peer_for_recovery() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let mut block = sample_block("forwarded-block");
        block.hash = protocol_block_hash(&block.header, "testnet").expect("block hash");
        let wire = serde_json::to_vec(&NetworkMessage::NewBlock {
            chain_id: "testnet".into(),
            block: block.clone(),
        })
        .expect("serialize forwarded block");

        dispatch_network_message_with_transport_peer(
            "testnet",
            &wire,
            Some("original-author"),
            Some("direct-neighbour"),
            &inner,
            &inbound_tx,
        );

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block {
                peer_id: Some(peer),
                block: received,
            }) if peer == "direct-neighbour" && received.hash == block.hash
        ));
        let guard = inner.lock().unwrap();
        let entry = guard
            .inbound_seen_cache
            .get(&message_id_for_block(&block))
            .expect("block provenance");
        assert_eq!(entry.peer_source.as_deref(), Some("original-author"));
    }

    #[test]
    fn same_tx_from_two_peers_is_accepted_once() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let tx = sample_tx("dedupe-tx");
        let wire = serde_json::to_vec(&NetworkMessage::NewTransaction {
            chain_id: "testnet".into(),
            transaction: tx.clone(),
        })
        .expect("serialize tx");

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        dispatch_network_message("testnet", &wire, Some("peer-b"), &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Transaction(received)) if received.txid == tx.txid
        ));
        assert!(inbound_rx.try_recv().is_err());
        let guard = inner.lock().unwrap();
        assert_eq!(guard.tx_inbound_accepted, 1);
        assert_eq!(guard.tx_inbound_duplicate, 1);
        let entry = guard.inbound_seen_cache.get("tx:dedupe-tx").unwrap();
        assert_eq!(entry.txid.as_deref(), Some("dedupe-tx"));
    }

    #[test]
    fn rebroadcast_does_not_loop_forever() {
        let (handle, _inbound_rx) = MemoryP2pHandle::new("testnet".into(), vec!["peer-a".into()]);
        let block = sample_block("loop-block");

        for _ in 0..32 {
            handle
                .broadcast_block(&block)
                .expect("broadcast should not fail");
        }

        let status = handle.status().expect("status should be available");
        assert_eq!(status.broadcasted_messages, 1);
        assert_eq!(status.outbound_duplicates_suppressed, 31);
        assert_eq!(status.relay_loop_prevented, 31);
    }

    #[test]
    fn inventory_requests_only_unknown_hashes() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        {
            let mut guard = inner.lock().unwrap();
            guard.known_block_hashes.insert("known-block".into());
        }
        let wire = serde_json::to_vec(&NetworkMessage::InvBlock {
            chain_id: "testnet".into(),
            hashes: vec![
                "known-block".into(),
                "new-block".into(),
                "new-block-2".into(),
            ],
        })
        .expect("serialize inventory");

        dispatch_network_message("testnet", &wire, Some("peer-inv"), &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::BlockInventory { hashes })
                if hashes == vec!["new-block".to_string(), "new-block-2".to_string()]
        ));
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inv_blocks_received, 1);
        assert_eq!(guard.inv_hashes_known, 1);
        assert_eq!(guard.inv_hashes_requested, 2);
    }

    #[test]
    fn inventory_request_fanout_is_capped() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let hashes = (0..MAX_INV_BLOCK_REQUEST_FANOUT + 10)
            .map(|idx| format!("inv-{idx}"))
            .collect::<Vec<_>>();
        let wire = serde_json::to_vec(&NetworkMessage::InvBlock {
            chain_id: "testnet".into(),
            hashes,
        })
        .expect("serialize inventory");

        dispatch_network_message("testnet", &wire, Some("peer-inv"), &inner, &inbound_tx);

        let requested = match inbound_rx.try_recv() {
            Ok(InboundEvent::BlockInventory { hashes }) => hashes.len(),
            other => panic!("expected block inventory event, got {other:?}"),
        };
        assert_eq!(requested, MAX_INV_BLOCK_REQUEST_FANOUT);
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inv_hashes_requested, MAX_INV_BLOCK_REQUEST_FANOUT);
        assert_eq!(
            guard.last_drop_reason.as_deref(),
            Some("inv_block_request_fanout_capped")
        );
    }

    #[test]
    fn peer_score_decreases_on_invalid_message() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, _inbound_rx) = crate::inbound_channel();

        dispatch_network_message(
            "testnet",
            b"not-json",
            Some("peer-invalid"),
            &inner,
            &inbound_tx,
        );

        let guard = inner.lock().unwrap();
        let health = guard.peer_book.get("peer-invalid").expect("peer health");
        assert!(health.score < 100);
        assert_eq!(health.fail_streak, 1);
        assert_eq!(guard.inbound_decode_failed, 1);
    }

    #[test]
    fn peer_score_recovers_after_good_behavior() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, _inbound_rx) = crate::inbound_channel();
        dispatch_network_message(
            "testnet",
            b"not-json",
            Some("peer-recover"),
            &inner,
            &inbound_tx,
        );
        let after_bad = inner
            .lock()
            .unwrap()
            .peer_book
            .get("peer-recover")
            .unwrap()
            .score;
        let wire = serde_json::to_vec(&NetworkMessage::NewTransaction {
            chain_id: "testnet".into(),
            transaction: Transaction {
                txid: "recover-tx".into(),
                version: 1,
                inputs: vec![],
                outputs: vec![],
                fee: 10,
                nonce: 1,
            },
        })
        .expect("serialize tx");

        dispatch_network_message("testnet", &wire, Some("peer-recover"), &inner, &inbound_tx);

        let guard = inner.lock().unwrap();
        let health = guard.peer_book.get("peer-recover").expect("peer health");
        assert!(health.score > after_bad);
        assert_eq!(guard.tx_inbound_accepted, 1);
    }

    #[test]
    fn repeated_chain_id_mismatch_suppresses_peer() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, _inbound_rx) = crate::inbound_channel();
        let wire = serde_json::to_vec(&NetworkMessage::NewTransaction {
            chain_id: "wrongnet".into(),
            transaction: Transaction {
                txid: "wrong-chain-tx".into(),
                version: 1,
                inputs: vec![],
                outputs: vec![],
                fee: 10,
                nonce: 1,
            },
        })
        .expect("serialize tx");

        for _ in 0..3 {
            dispatch_network_message(
                "testnet",
                &wire,
                Some("peer-wrong-chain"),
                &inner,
                &inbound_tx,
            );
        }

        let guard = inner.lock().unwrap();
        let health = guard
            .peer_book
            .get("peer-wrong-chain")
            .expect("peer health");
        assert!(health.score < 100);
        assert!(!health.connected);
        assert!(!health.chain_id_compatible);
        assert!(health.suppressed_until_unix > now_unix());
        assert_eq!(health.chain_mismatch_streak, 3);
    }

    #[test]
    fn compatible_connected_peers_exclude_chain_mismatch_peers() {
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            chain_id: "testnet".into(),
            connection_slot_budget: 8,
            ..InnerState::default()
        };
        state.peer_book.insert(
            "peer-compatible".into(),
            PeerHealth {
                connected: true,
                remote_chain_id: Some("testnet".into()),
                chain_id_compatible: true,
                last_seen_unix: Some(now_unix()),
                ..PeerHealth::default()
            },
        );
        state.peer_book.insert(
            "peer-wrong-chain".into(),
            PeerHealth {
                connected: true,
                remote_chain_id: Some("wrongnet".into()),
                chain_id_compatible: false,
                last_seen_unix: Some(now_unix()),
                ..PeerHealth::default()
            },
        );

        state.active_connections.insert("peer-compatible".into(), 1);
        state
            .active_connections
            .insert("peer-wrong-chain".into(), 1);

        refresh_connected_peers_from_health(&mut state);

        assert_eq!(state.connected_peers, vec!["peer-compatible".to_string()]);
    }

    #[test]
    fn indirect_gossip_author_does_not_become_a_connected_transport_peer() {
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            ..InnerState::default()
        };
        let peer = "peer-indirect-gossip";
        score_peer_message_outcome(&mut state, peer, PeerMessageOutcome::ValidRelay, now_unix());

        refresh_connected_peers_from_health(&mut state);
        let recovery = peer_recovery_snapshot(&state).13;

        assert!(state
            .peer_book
            .get(peer)
            .is_some_and(|health| !health.connected));
        assert!(state.connected_peers.is_empty());
        assert!(recovery
            .iter()
            .any(|entry| entry.peer_id == peer && !entry.connected && !entry.eligible_for_sync));
    }

    #[test]
    fn real_transport_session_controls_connected_and_selected_sync_surfaces() {
        let mut state = InnerState {
            mode: P2P_MODE_LIBP2P_REAL.into(),
            sync_selection_stickiness_secs: 30,
            ..InnerState::default()
        };
        let peer = "peer-direct-session";
        state.peer_book.insert(
            peer.into(),
            PeerHealth {
                connected: true,
                chain_id_compatible: true,
                ..PeerHealth::default()
            },
        );
        state.active_connections.insert(peer.into(), 1);

        refresh_connected_peers_from_health(&mut state);
        let ranked = sync_candidates_snapshot(&state);
        assert_eq!(state.connected_peers, vec![peer.to_string()]);
        assert_eq!(
            update_selected_sync_peer(&mut state, &ranked, now_unix()).as_deref(),
            Some(peer)
        );

        state.active_connections.clear();
        refresh_connected_peers_from_health(&mut state);
        let ranked = sync_candidates_snapshot(&state);
        assert!(state.connected_peers.is_empty());
        assert_eq!(
            update_selected_sync_peer(&mut state, &ranked, now_unix()),
            None
        );
    }

    #[test]
    fn per_peer_inbound_message_budget_rate_limits_noisy_peer() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, _inbound_rx) = crate::inbound_channel();
        let wire = encode_network_message_for_transport(
            &inner,
            &NetworkMessage::GetTips {
                chain_id: "testnet".into(),
                inventory: None,
            },
        )
        .expect("serialize get tips");

        for _ in 0..=PEER_MAX_INBOUND_MESSAGES_PER_WINDOW {
            dispatch_network_message("testnet", &wire, Some("peer-noisy"), &inner, &inbound_tx);
        }

        let guard = inner.lock().unwrap();
        assert!(guard.peer_message_rate_limited_count >= 1);
        assert_eq!(
            guard.last_drop_reason.as_deref(),
            Some("peer_inbound_rate_limited")
        );
        assert!(guard.peer_book.get("peer-noisy").unwrap().score < PEER_SCORE_MAX);
    }

    #[test]
    fn duplicate_block_announcement_is_ignored() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let wire = serde_json::to_vec(&NetworkMessage::NewBlockHash {
            chain_id: "testnet".into(),
            hash: "block-x".into(),
        })
        .expect("serialize block announcement");

        dispatch_network_message("testnet", &wire, None, &inner, &inbound_tx);
        dispatch_network_message("testnet", &wire, None, &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::BlockAnnouncement { .. })
        ));
        assert!(inbound_rx.try_recv().is_err());
    }

    #[test]
    fn unknown_block_announcement_can_be_observed_for_get_block_flow() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let wire = serde_json::to_vec(&NetworkMessage::BlockAnnounce {
            chain_id: "testnet".into(),
            hash: "unknown-block".into(),
        })
        .expect("serialize block announce");

        dispatch_network_message("testnet", &wire, None, &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::BlockAnnouncement { hash }) if hash == "unknown-block"
        ));
    }

    #[test]
    fn full_block_fallback_and_new_block_share_canonical_shape_validation() {
        let invalid = Block {
            hash: "00".repeat(32),
            header: pulsedag_core::types::BlockHeader {
                version: 1,
                parents: vec!["11".repeat(32)],
                timestamp: 1,
                difficulty: 1,
                nonce: 1,
                merkle_root: compute_merkle_root(&[]),
                state_root: "22".repeat(32),
                blue_score: 1,
                height: 1,
            },
            transactions: vec![],
        };

        let new_block_inner = Arc::new(Mutex::new(InnerState::default()));
        let (new_block_tx, mut new_block_rx) = crate::inbound_channel();
        let new_block_wire = serde_json::to_vec(&NetworkMessage::NewBlock {
            chain_id: "testnet".into(),
            block: invalid.clone(),
        })
        .expect("serialize invalid new block");
        dispatch_network_message(
            "testnet",
            &new_block_wire,
            Some("peer-a"),
            &new_block_inner,
            &new_block_tx,
        );

        let fallback_inner = Arc::new(Mutex::new(InnerState::default()));
        let (fallback_tx, mut fallback_rx) = crate::inbound_channel();
        let fallback_wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(invalid.clone()),
            request_id: None,
            request_hash: Some(invalid.hash.clone()),
        })
        .expect("serialize invalid fallback block data");
        dispatch_network_message(
            "testnet",
            &fallback_wire,
            Some("peer-a"),
            &fallback_inner,
            &fallback_tx,
        );

        assert!(new_block_rx.try_recv().is_err());
        assert!(fallback_rx.try_recv().is_err());

        let new_block_guard = new_block_inner.lock().unwrap();
        let fallback_guard = fallback_inner.lock().unwrap();
        assert_eq!(new_block_guard.invalid_blocks_received, 1);
        assert_eq!(fallback_guard.invalid_blocks_received, 1);
        assert_eq!(
            new_block_guard.last_drop_reason.as_deref(),
            Some("invalid_block_block_hash_mismatch")
        );
        assert_eq!(
            fallback_guard.last_drop_reason.as_deref(),
            Some("invalid_block_data_block_hash_mismatch")
        );
    }

    #[test]
    fn block_data_message_delivers_full_block_to_acceptance_path() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let block = Block {
            hash: "block-data-1".into(),
            header: pulsedag_core::types::BlockHeader {
                version: 1,
                parents: vec![],
                timestamp: 1,
                difficulty: 1,
                nonce: 1,
                merkle_root: "mr".into(),
                state_root: "sr".into(),
                blue_score: 1,
                height: 1,
            },
            transactions: vec![],
        };
        let wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(block.clone()),
            request_id: None,
            request_hash: Some(block.hash.clone()),
        })
        .expect("serialize block data");

        dispatch_network_message("testnet", &wire, None, &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block { block: received, .. }) if received.hash == block.hash
        ));
    }

    #[test]
    fn block_data_chain_id_mismatch_is_dropped_before_node_acceptance() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let block = Block {
            hash: "wrong-chain-block".into(),
            header: pulsedag_core::types::BlockHeader {
                version: 1,
                parents: vec![],
                timestamp: 1,
                difficulty: 1,
                nonce: 1,
                merkle_root: "mr".into(),
                state_root: "sr".into(),
                blue_score: 1,
                height: 1,
            },
            transactions: vec![],
        };
        let wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "wrongnet".into(),
            block: Some(block),
            request_id: None,
            request_hash: None,
        })
        .expect("serialize block data");

        dispatch_network_message("testnet", &wire, None, &inner, &inbound_tx);

        assert!(inbound_rx.try_recv().is_err());
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_chain_mismatch_dropped, 1);
        assert_eq!(
            guard.last_drop_reason.as_deref(),
            Some("chain_mismatch_block_data")
        );
    }

    #[test]
    fn v2_2_12_block_chain_id_mismatches_are_dropped_and_counted() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let block = Block {
            hash: "foreign-block".into(),
            header: pulsedag_core::types::BlockHeader {
                version: 1,
                parents: vec!["genesis".into()],
                timestamp: 1,
                difficulty: 1,
                nonce: 1,
                merkle_root: "mr".into(),
                state_root: "sr".into(),
                blue_score: 1,
                height: 1,
            },
            transactions: vec![],
        };
        let messages = [
            serde_json::to_vec(&NetworkMessage::NewBlock {
                chain_id: "wrongnet".into(),
                block: block.clone(),
            })
            .expect("serialize wrong-chain block"),
            serde_json::to_vec(&NetworkMessage::BlockAnnounce {
                chain_id: "wrongnet".into(),
                hash: block.hash.clone(),
            })
            .expect("serialize wrong-chain announce"),
            serde_json::to_vec(&NetworkMessage::BlockData {
                chain_id: "wrongnet".into(),
                block: Some(block),
                request_id: None,
                request_hash: None,
            })
            .expect("serialize wrong-chain blockdata"),
        ];

        for wire in messages {
            dispatch_network_message("testnet", &wire, Some("peer-wrong"), &inner, &inbound_tx);
        }

        assert!(inbound_rx.try_recv().is_err());
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_chain_mismatch_dropped, 3);
        assert_eq!(guard.inbound_messages, 0);
        assert_eq!(
            guard.last_drop_reason.as_deref(),
            Some("chain_mismatch_block_data")
        );
    }

    #[test]
    fn v2_2_12_duplicate_blockdata_is_delivered_once_and_counted() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let block = Block {
            hash: "duplicate-blockdata".into(),
            header: pulsedag_core::types::BlockHeader {
                version: 1,
                parents: vec!["genesis".into()],
                timestamp: 1,
                difficulty: 1,
                nonce: 1,
                merkle_root: "mr".into(),
                state_root: "sr".into(),
                blue_score: 1,
                height: 1,
            },
            transactions: vec![],
        };
        let wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(block.clone()),
            request_id: None,
            request_hash: Some(block.hash.clone()),
        })
        .expect("serialize block data");

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        dispatch_network_message("testnet", &wire, Some("peer-b"), &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block { block: received, .. }) if received.hash == block.hash
        ));
        assert!(inbound_rx.try_recv().is_err());
        let guard = inner.lock().unwrap();
        assert_eq!(guard.inbound_messages, 1);
        assert_eq!(guard.inbound_duplicates_suppressed, 1);
        assert_eq!(
            guard.last_drop_reason.as_deref(),
            Some("duplicate_block_data")
        );
    }

    #[test]
    fn correlated_blockdata_reenters_acceptance_after_prior_generic_relay() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let block = Block {
            hash: "correlated-recovery-block".into(),
            header: pulsedag_core::types::BlockHeader {
                version: 1,
                parents: vec!["genesis".into()],
                timestamp: 1,
                difficulty: 1,
                nonce: 1,
                merkle_root: "mr".into(),
                state_root: "sr".into(),
                blue_score: 1,
                height: 1,
            },
            transactions: vec![],
        };

        let generic_wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(block.clone()),
            request_id: None,
            request_hash: Some(block.hash.clone()),
        })
        .expect("serialize generic block data");
        dispatch_network_message(
            "testnet",
            &generic_wire,
            Some("peer-a"),
            &inner,
            &inbound_tx,
        );
        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block { block: received, .. }) if received.hash == block.hash
        ));

        let request_id = "selected-recovery-request".to_string();
        inner.lock().unwrap().outstanding_getblock_requests.insert(
            request_id.clone(),
            OutstandingGetBlockRequest {
                request_id: request_id.clone(),
                target_peer_id: "peer-a".into(),
                block_hash: block.hash.clone(),
                completed: false,
            },
        );
        let correlated_wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(block.clone()),
            request_id: Some(request_id),
            request_hash: Some(block.hash.clone()),
        })
        .expect("serialize correlated block data");
        dispatch_network_message(
            "testnet",
            &correlated_wire,
            Some("peer-a"),
            &inner,
            &inbound_tx,
        );

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block { block: received, .. }) if received.hash == block.hash
        ));
        assert!(inbound_rx.try_recv().is_err());

        let guard = inner.lock().unwrap();
        assert_eq!(guard.getblock_responses_correlated_total, 1);
        assert_eq!(guard.peer_addressed_getblock_response_total, 1);
        assert_eq!(guard.duplicate_correlated_response_total, 0);
        assert_eq!(guard.inbound_duplicates_suppressed, 0);
        assert_eq!(guard.duplicate_blocks_received, 1);
        assert_eq!(guard.inbound_messages, 2);
    }

    #[test]
    fn peer_addressed_blockdata_requires_exact_request_peer_and_hash() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let block = Block {
            hash: "correlated-exact-block".into(),
            header: pulsedag_core::types::BlockHeader {
                version: 1,
                parents: vec!["genesis".into()],
                timestamp: 1,
                difficulty: 1,
                nonce: 1,
                merkle_root: "mr".into(),
                state_root: "sr".into(),
                blue_score: 1,
                height: 1,
            },
            transactions: vec![],
        };
        let request_id = "correlated-exact-request".to_string();
        inner.lock().unwrap().outstanding_getblock_requests.insert(
            request_id.clone(),
            OutstandingGetBlockRequest {
                request_id: request_id.clone(),
                target_peer_id: "peer-a".into(),
                block_hash: block.hash.clone(),
                completed: false,
            },
        );

        let exact_wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(block.clone()),
            request_id: Some(request_id.clone()),
            request_hash: Some(block.hash.clone()),
        })
        .expect("serialize exact correlated block data");
        dispatch_network_message("testnet", &exact_wire, Some("peer-b"), &inner, &inbound_tx);
        assert!(inbound_rx.try_recv().is_err());
        {
            let guard = inner.lock().unwrap();
            assert_eq!(guard.wrong_peer_response_total, 1);
            assert_eq!(
                guard.last_drop_reason.as_deref(),
                Some("uncorrelated_block_data_response")
            );
            assert!(
                !guard
                    .outstanding_getblock_requests
                    .get(&request_id)
                    .unwrap()
                    .completed
            );
        }

        let wrong_hash_wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(block.clone()),
            request_id: Some(request_id.clone()),
            request_hash: Some("other-hash".into()),
        })
        .expect("serialize wrong-hash correlated block data");
        dispatch_network_message(
            "testnet",
            &wrong_hash_wire,
            Some("peer-a"),
            &inner,
            &inbound_tx,
        );
        assert!(inbound_rx.try_recv().is_err());

        let missing_hash_wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(block.clone()),
            request_id: Some(request_id.clone()),
            request_hash: None,
        })
        .expect("serialize missing-hash correlated block data");
        dispatch_network_message(
            "testnet",
            &missing_hash_wire,
            Some("peer-a"),
            &inner,
            &inbound_tx,
        );
        assert!(inbound_rx.try_recv().is_err());
        {
            let guard = inner.lock().unwrap();
            assert_eq!(guard.wrong_hash_response_total, 2);
            assert!(
                !guard
                    .outstanding_getblock_requests
                    .get(&request_id)
                    .unwrap()
                    .completed
            );
        }

        dispatch_network_message("testnet", &exact_wire, Some("peer-a"), &inner, &inbound_tx);
        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Block { block: received, .. }) if received.hash == block.hash
        ));
        assert!(inbound_rx.try_recv().is_err());

        let guard = inner.lock().unwrap();
        assert_eq!(guard.getblock_responses_correlated_total, 1);
        assert_eq!(guard.peer_addressed_getblock_response_total, 1);
        assert!(
            guard
                .outstanding_getblock_requests
                .get(&request_id)
                .unwrap()
                .completed
        );
    }

    #[test]
    fn peer_addressed_missing_blockdata_requires_exact_request_peer_and_hash() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let request_id = "missing-recovery-request".to_string();
        let block_hash = "missing-recovery-block".to_string();
        inner.lock().unwrap().outstanding_getblock_requests.insert(
            request_id.clone(),
            OutstandingGetBlockRequest {
                request_id: request_id.clone(),
                target_peer_id: "peer-a".into(),
                block_hash: block_hash.clone(),
                completed: false,
            },
        );
        let wire = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: None,
            request_id: Some(request_id.clone()),
            request_hash: Some(block_hash.clone()),
        })
        .expect("serialize correlated missing block data");

        dispatch_network_message("testnet", &wire, Some("peer-b"), &inner, &inbound_tx);
        assert!(inbound_rx.try_recv().is_err());
        {
            let guard = inner.lock().unwrap();
            assert_eq!(guard.wrong_peer_response_total, 1);
            assert!(
                !guard
                    .outstanding_getblock_requests
                    .get(&request_id)
                    .unwrap()
                    .completed
            );
        }

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::BlockDataMissing {
                hash: Some(hash),
                peer_id: Some(peer),
                request_id: Some(id),
            }) if hash == block_hash && peer == "peer-a" && id == request_id
        ));
        assert!(inbound_rx.try_recv().is_err());

        dispatch_network_message("testnet", &wire, Some("peer-a"), &inner, &inbound_tx);
        assert!(inbound_rx.try_recv().is_err());

        let guard = inner.lock().unwrap();
        assert_eq!(guard.getblock_responses_correlated_total, 1);
        assert_eq!(guard.peer_addressed_getblock_response_total, 1);
        assert_eq!(guard.duplicate_correlated_response_total, 1);
        assert!(
            guard
                .outstanding_getblock_requests
                .get(&request_id)
                .unwrap()
                .completed
        );
    }

    #[test]
    fn tips_message_delivers_remote_tips_for_catchup_requests() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let wire = encode_network_message_for_transport(
            &inner,
            &NetworkMessage::Tips {
                chain_id: "testnet".into(),
                tips: vec!["remote-tip-1".into(), "remote-tip-2".into()],
                inventory: None,
            },
        )
        .expect("serialize tips");

        dispatch_network_message("testnet", &wire, None, &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::Tips { tips }) if tips == vec!["remote-tip-1".to_string(), "remote-tip-2".to_string()]
        ));
    }

    #[test]
    fn getblock_message_delivers_missing_block_request() {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let (inbound_tx, mut inbound_rx) = crate::inbound_channel();
        let wire = serde_json::to_vec(&NetworkMessage::GetBlock {
            chain_id: "testnet".into(),
            hash: "missing-block".into(),
            request_id: None,
            requesting_peer_id: None,
            requested_peer_id: None,
            request_kind: Some("generic".into()),
        })
        .expect("serialize getblock");

        dispatch_network_message("testnet", &wire, None, &inner, &inbound_tx);

        assert!(matches!(
            inbound_rx.try_recv(),
            Ok(InboundEvent::GetBlock { hash, .. }) if hash == "missing-block"
        ));
    }

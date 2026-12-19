
    use super::*;
    use pulsedag_p2p::RemoteSelectedTipStatus;

    fn remote(peer_id: &str, selected_height: u64) -> RemoteSelectedTipStatus {
        RemoteSelectedTipStatus {
            peer_id: peer_id.to_string(),
            selected_height,
            connected: true,
            direct_request_capable: true,
            ..RemoteSelectedTipStatus::default()
        }
    }

    fn local_inventory(selected_height: u64) -> TipInventoryStatus {
        TipInventoryStatus {
            selected_height: Some(selected_height),
            ..TipInventoryStatus::default()
        }
    }

    fn matching_remote(peer_id: &str, local: &TipInventoryStatus) -> RemoteSelectedTipStatus {
        let mut remote = remote(peer_id, local.selected_height.unwrap_or_default());
        remote.selected_tip = local.selected_tip.clone();
        remote.ordered_dag_tip = local.ordered_dag_tip.clone();
        remote.state_root_digest = local.state_root_digest.clone();
        remote
    }

    #[test]
    fn task27_rejoin_uses_only_exact_eligible_peer_with_highest_gap() {
        let status = P2pStatus {
            remote_selected_tip_inventory: vec![
                remote("legacy-high", 500),
                remote("v2-b", 220),
                remote("v2-a", 220),
                remote("v2-low", 210),
            ],
            ..P2pStatus::default()
        };
        let eligible = vec!["v2-a".to_string(), "v2-b".to_string(), "v2-low".to_string()];

        assert_eq!(
            task27_rejoin_peer_for_reconcile(&status, &eligible, &local_inventory(200)),
            Some(("v2-a".to_string(), 220, false))
        );
        assert_eq!(
            task27_rejoin_peer_for_reconcile(&status, &eligible, &local_inventory(220)),
            None
        );
    }

    #[test]
    fn task27_idle_detection_ignores_generic_fetch_backlog() {
        let task27_pending = task27_owned_pending_work(0, 0, false, false, false);
        let mut tracker = RecoveryProgressTrackerV1::new(30);
        let decision = tracker.observe(RecoveryProgressObservationV1 {
            local_selected_height: 14,
            network_selected_height: Some(17),
            same_height_divergence: false,
            compatible_peer_available: true,
            pending_requests: task27_pending,
            inflight_requests: 0,
            pending_missing_parents: 0,
            orphan_count: 0,
            missing_parent_responses: 0,
            orphan_reprocess_attempts: 0,
            orphan_reprocess_successes: 0,
        });
        assert!(matches!(
            decision,
            RecoveryProgressDecisionV1::ScheduleRecovery { gap: 3, .. }
        ));
    }

    #[test]
    fn activated_v2_selected_segment_routes_missing_parents_to_session_peer() {
        assert_eq!(
            activated_v2_missing_parent_fetch_route(true, true, Some("peer-selected"), true),
            ActivatedV2MissingParentFetchRoute::SelectedPeer("peer-selected".to_string())
        );
        assert_eq!(
            activated_v2_missing_parent_fetch_route(true, true, Some("peer-selected"), false),
            ActivatedV2MissingParentFetchRoute::Suppressed
        );
        assert_eq!(
            activated_v2_missing_parent_fetch_route(false, true, None, false),
            ActivatedV2MissingParentFetchRoute::Generic
        );
    }

    #[test]
    fn selected_segment_replans_only_when_peer_is_not_direct_and_idle() {
        let direct = vec!["peer-direct".to_string()];
        assert!(selected_segment_session_should_replan(
            "peer-forwarded",
            &direct,
            0
        ));
        assert!(!selected_segment_session_should_replan(
            "peer-forwarded",
            &direct,
            1
        ));
        assert!(!selected_segment_session_should_replan(
            "peer-direct",
            &direct,
            0
        ));
    }

    #[test]
    fn task27_rejoin_detects_same_height_tip_order_or_state_divergence() {
        let local = TipInventoryStatus {
            selected_tip: Some("local-tip".to_string()),
            selected_height: Some(220),
            ordered_dag_tip: Some("local-order".to_string()),
            state_root_digest: Some("local-root".to_string()),
            ..TipInventoryStatus::default()
        };
        let mut v2_b = matching_remote("v2-b", &local);
        v2_b.state_root_digest = Some("remote-root".to_string());
        let mut v2_a = matching_remote("v2-a", &local);
        v2_a.selected_tip = Some("remote-tip".to_string());
        let mut legacy = matching_remote("legacy", &local);
        legacy.ordered_dag_tip = Some("legacy-order".to_string());
        let status = P2pStatus {
            remote_selected_tip_inventory: vec![
                legacy,
                matching_remote("v2-match", &local),
                v2_b,
                v2_a,
            ],
            ..P2pStatus::default()
        };
        let eligible = vec![
            "v2-a".to_string(),
            "v2-b".to_string(),
            "v2-match".to_string(),
        ];

        assert_eq!(
            task27_rejoin_peer_for_reconcile(&status, &eligible, &local),
            Some(("v2-a".to_string(), 220, true))
        );

        let matching_status = P2pStatus {
            remote_selected_tip_inventory: vec![
                matching_remote("v2-a", &local),
                matching_remote("v2-b", &local),
            ],
            ..P2pStatus::default()
        };
        assert_eq!(
            task27_rejoin_peer_for_reconcile(&matching_status, &eligible, &local),
            None
        );
    }

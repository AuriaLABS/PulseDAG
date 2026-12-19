
    use super::startup_status_view;
    use crate::api::NodeRuntimeStats;

    #[test]
    fn startup_view_reports_replay_path_coherently() {
        let runtime = NodeRuntimeStats {
            startup_path: "full_replay".to_string(),
            startup_snapshot_exists: false,
            ..NodeRuntimeStats::default()
        };
        let view = startup_status_view(&runtime);
        assert_eq!(view.bootstrap_mode, "replay");
        assert!(view.replay_required);
        assert!(!view.fastboot_used);
        assert!(view.fallback_reason.is_none());
    }

    #[test]
    fn startup_view_reports_recovery_fallback_coherently() {
        let runtime = NodeRuntimeStats {
            startup_path: "fallback_full_replay".to_string(),
            startup_fallback_reason: Some("snapshot validation failed".to_string()),
            ..NodeRuntimeStats::default()
        };
        let view = startup_status_view(&runtime);
        assert_eq!(view.bootstrap_mode, "recovery_fallback");
        assert!(view.replay_required);
        assert!(view.fallback_reason.is_some());
    }

    #[test]
    fn startup_view_prevents_contradictory_fastboot_flags() {
        let runtime = NodeRuntimeStats {
            startup_path: "full_replay".to_string(),
            startup_fastboot_used: true,
            startup_snapshot_validated: true,
            startup_delta_applied: true,
            startup_replay_required: false,
            ..NodeRuntimeStats::default()
        };
        let view = startup_status_view(&runtime);
        assert!(!view.fastboot_used);
        assert!(!view.snapshot_validated);
        assert!(!view.delta_applied);
        assert!(view.replay_required);
    }

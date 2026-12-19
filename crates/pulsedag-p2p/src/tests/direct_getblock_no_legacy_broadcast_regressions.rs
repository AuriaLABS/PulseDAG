
    use super::*;

    #[test]
    fn direct_mode_rejects_legacy_broadcast_before_queuing() {
        assert!(enforce_getblock_legacy_broadcast_policy(false).is_ok());
        assert!(matches!(
            enforce_getblock_legacy_broadcast_policy(true),
            Err(PulseError::Internal(_))
        ));
    }

    #[test]
    fn deployed_getblock_mode_remains_off() {
        assert!(!std::hint::black_box(DIRECT_GETBLOCK_LIVE_REQUESTS_ENABLED));
        assert!(
            enforce_getblock_legacy_broadcast_policy(DIRECT_GETBLOCK_LIVE_REQUESTS_ENABLED).is_ok()
        );
    }

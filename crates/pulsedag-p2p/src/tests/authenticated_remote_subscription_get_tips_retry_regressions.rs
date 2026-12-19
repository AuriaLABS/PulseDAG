
    use super::should_retry_get_tips_on_remote_sync_subscription_v1;

    #[test]
    fn authenticated_remote_sync_subscription_retries_once_not_on_early_tcp_connect() {
        assert!(!should_retry_get_tips_on_remote_sync_subscription_v1(
            "pulse-rejoin",
            "pulse-rejoin-sync",
            false,
            false,
        ));
        assert!(should_retry_get_tips_on_remote_sync_subscription_v1(
            "pulse-rejoin",
            "pulse-rejoin-sync",
            true,
            false,
        ));
        assert!(!should_retry_get_tips_on_remote_sync_subscription_v1(
            "pulse-rejoin",
            "pulse-rejoin-sync",
            true,
            true,
        ));
    }

    #[test]
    fn unrelated_topics_and_other_chains_cannot_trigger_sync_replay() {
        for unrelated_topic in [
            "pulse-rejoin-blocks",
            "other-chain-sync",
            "pulse-rejoin-sync-extra",
            "",
        ] {
            assert!(!should_retry_get_tips_on_remote_sync_subscription_v1(
                "pulse-rejoin",
                unrelated_topic,
                true,
                false,
            ));
        }
    }

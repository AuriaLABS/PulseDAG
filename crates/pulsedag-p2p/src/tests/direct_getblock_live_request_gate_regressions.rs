
    use super::*;

    #[test]
    fn live_direct_sender_is_inactive_until_full_duplex_and_5n_rejoin_review() {
        // Prevent Clippy treating a compile-time constant assertion as a no-op.
        assert!(!std::hint::black_box(DIRECT_GETBLOCK_LIVE_REQUESTS_ENABLED));
    }

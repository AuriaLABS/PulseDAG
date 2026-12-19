
    use super::{
        fast_sync_authority_release_requires_tip_refresh, fast_sync_authority_requires_tip_probe,
        select_live_getblock_response_block, should_send_getblock_response,
    };

    #[test]
    fn tip_refresh_is_requested_only_when_fast_sync_releases_authority() {
        assert!(fast_sync_authority_release_requires_tip_refresh(
            true, false
        ));
        assert!(!fast_sync_authority_release_requires_tip_refresh(
            true, true
        ));
        assert!(!fast_sync_authority_release_requires_tip_refresh(
            false, false
        ));
        assert!(!fast_sync_authority_release_requires_tip_refresh(
            false, true
        ));
    }

    #[test]
    fn broadcast_getblock_miss_is_silent_but_correlated_miss_is_answered() {
        assert!(!should_send_getblock_response(None, false));
        assert!(should_send_getblock_response(None, true));
        assert!(should_send_getblock_response(Some("request-1"), false));
        assert!(should_send_getblock_response(Some("request-1"), true));
    }

    #[test]
    fn getblock_can_serve_activated_v2_retained_block_outside_authoritative_dag() {
        let chain = pulsedag_core::genesis::init_chain_state("getblock-retained-test".to_string());
        let mut retained = chain
            .dag
            .blocks
            .get(&chain.dag.genesis_hash)
            .expect("genesis block")
            .clone();
        retained.hash = "activated-v2-retained".to_string();

        assert!(!chain.dag.blocks.contains_key(&retained.hash));
        assert_eq!(
            select_live_getblock_response_block(&retained.hash, &chain, Some(&retained))
                .map(|block| block.hash.as_str()),
            Some(retained.hash.as_str())
        );
        assert!(select_live_getblock_response_block("unknown", &chain, Some(&retained)).is_none());
    }

    #[test]
    fn capability_tip_probe_runs_only_while_authority_is_active_and_due() {
        assert!(fast_sync_authority_requires_tip_probe(true, None, 100));
        assert!(!fast_sync_authority_requires_tip_probe(false, None, 100));
        assert!(!fast_sync_authority_requires_tip_probe(true, Some(98), 100));
        assert!(fast_sync_authority_requires_tip_probe(true, Some(95), 100));
    }

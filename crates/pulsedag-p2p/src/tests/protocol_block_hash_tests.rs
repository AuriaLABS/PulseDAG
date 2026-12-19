
    use super::*;

    fn sample_header(version: u32) -> BlockHeader {
        BlockHeader {
            version,
            parents: vec!["11".repeat(32)],
            timestamp: 1_700_000_000,
            difficulty: 42,
            nonce: 7,
            merkle_root: compute_merkle_root(&[]),
            state_root: "22".repeat(32),
            blue_score: 1,
            height: 1,
        }
    }

    #[test]
    fn protocol_hash_dispatches_legacy_v1_and_chain_bound_v2() {
        let chain_id = "pulsedag-private-v2.4.0";
        let v1 = sample_header(BLOCK_HEADER_VERSION_V1);
        assert_eq!(
            protocol_block_hash(&v1, chain_id),
            Some(compute_block_hash(&v1))
        );

        let v2 = sample_header(BLOCK_HEADER_VERSION_V2);
        let expected_v2 = compute_block_hash_v2(&v2, chain_id).unwrap();
        assert_eq!(
            protocol_block_hash(&v2, chain_id).as_deref(),
            Some(expected_v2.as_str())
        );
        assert_ne!(compute_block_hash(&v2), expected_v2);
    }

    #[test]
    fn inbound_v2_block_shape_uses_chain_bound_hash() {
        let chain_id = "pulsedag-private-v2.4.0";
        let header = sample_header(BLOCK_HEADER_VERSION_V2);
        let block = Block {
            hash: compute_block_hash_v2(&header, chain_id).unwrap(),
            header,
            transactions: vec![],
        };

        assert_eq!(validate_inbound_block_shape(&block, chain_id), Ok(()));
        assert_eq!(
            validate_inbound_block_shape(&block, "pulsedag-other-chain"),
            Err("block_hash_mismatch")
        );
    }

    #[test]
    fn unknown_header_version_fails_closed() {
        let header = sample_header(99);
        assert_eq!(
            protocol_block_hash(&header, "pulsedag-private-v2.4.0"),
            None
        );
    }

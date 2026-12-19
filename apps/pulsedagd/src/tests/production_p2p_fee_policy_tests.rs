
    use super::*;

    fn tx_with_fee(fee: u64, nonce: u64) -> pulsedag_core::types::Transaction {
        pulsedag_core::types::Transaction {
            txid: format!("p2p-production-fee-{fee}-{nonce}"),
            version: pulsedag_core::TRANSACTION_VERSION_V1,
            inputs: Vec::new(),
            outputs: Vec::new(),
            fee,
            nonce,
        }
    }

    fn rejection_code(result: &TxAcceptanceResult) -> Option<&str> {
        match result {
            TxAcceptanceResult::Rejected(reason) => {
                pulsedag_core::mempool_policy_rejection_code_from_reason_v3(reason)
            }
            _ => None,
        }
    }

    #[test]
    fn inbound_p2p_applies_production_fee_bounds_before_insertion() {
        let mut state =
            pulsedag_core::genesis::init_chain_state("p2p-production-fee-policy".to_string());
        let rejected_before = state.mempool.counters.rejected_total;
        let zero_fee =
            accept_inbound_p2p_transaction_with_result(tx_with_fee(0, 1), &mut state, None);
        assert_eq!(
            rejection_code(&zero_fee),
            Some("MEMPOOL_V3_BELOW_MIN_RELAY_FEE_RATE")
        );
        let over_max = pulsedag_core::MempoolPolicyV3::production_default()
            .max_transaction_fee
            .checked_add(1)
            .expect("production max leaves room for max+1 regression");
        let excessive_fee =
            accept_inbound_p2p_transaction_with_result(tx_with_fee(over_max, 2), &mut state, None);
        assert_eq!(
            rejection_code(&excessive_fee),
            Some("MEMPOOL_V3_ABOVE_MAX_TRANSACTION_FEE")
        );
        assert!(state.mempool.transactions.is_empty());
        assert!(state.mempool.spent_outpoints.is_empty());
        assert_eq!(
            state.mempool.counters.rejected_total,
            rejected_before.saturating_add(2)
        );
    }

use crate::api::ApiResponse;
use axum::Json;

#[derive(Debug, serde::Serialize)]
pub struct PowInfoData {
    pub algorithm: String,
    pub engine: String,
    pub status: String,
    pub target_model: String,
    pub comparison_width: String,
    pub header_adapter: String,
    pub production_ready: bool,
    pub kaspa_consensus_compatible: bool,
    pub notes: Vec<String>,
}

pub(super) fn evaluated_engine(hash: Option<&str>) -> &'static str {
    match hash {
        Some(_) => pulsedag_core::canonical_pow_engine().engine_name(),
        None => "preimage-rejected",
    }
}

pub async fn get_pow_info() -> Json<ApiResponse<PowInfoData>> {
    let engine = pulsedag_core::canonical_pow_engine();
    Json(ApiResponse::ok(PowInfoData {
        algorithm: engine.algorithm_name().to_string(),
        engine: engine.engine_name().to_string(),
        status: "active-devnet".to_string(),
        target_model: "pow_hash <= target".to_string(),
        comparison_width: "256-bit".to_string(),
        header_adapter: "pulsedag-canonical-v2.2.10".to_string(),
        production_ready: false,
        kaspa_consensus_compatible: false,
        notes: vec![
            "The algorithm and engine identify the current core proof implementation.".to_string(),
            "PulseDAG header and consensus rules are PulseDAG-specific and do not implement full Kaspa consensus compatibility.".to_string(),
            "PoW exposure is devnet-oriented and not production-ready.".to_string(),
        ],
    }))
}

#[cfg(test)]
mod tests {
    use super::get_pow_info;
    use crate::handlers::{
        pow_check::{post_pow_check_header, PowCheckHeaderRequest},
        pow_hash::{post_pow_hash_header, PowHashHeaderRequest},
    };
    use axum::Json;
    use pulsedag_core::{canonical_pow_engine, pow_validation_result, BlockHeader};

    #[tokio::test]
    async fn pow_reports_final_metadata() {
        let response = get_pow_info().await.0;
        let data = response.data.expect("pow data expected");
        assert_ne!(data.status, "scaffold");
        let engine = canonical_pow_engine();
        assert_eq!(data.algorithm, pulsedag_core::selected_pow_name());
        assert_eq!(data.algorithm, engine.algorithm_name());
        assert_eq!(data.engine, engine.engine_name());
        // Activating a new proof must be a deliberate, separately reviewed change.
        assert_eq!(data.algorithm, "kHeavyHash");
        assert_eq!(data.engine, "kaspa-kheavyhash");
        assert_eq!(data.comparison_width, "256-bit");
        assert!(!data.production_ready);
        assert!(!data.kaspa_consensus_compatible);
    }

    #[tokio::test]
    async fn pow_diagnostics_only_report_an_engine_when_core_returns_a_digest() {
        let mut header = BlockHeader {
            version: 1,
            parents: vec!["aa".repeat(32)],
            timestamp: 1_700_000_000,
            difficulty: 4,
            nonce: 42,
            merkle_root: "bb".repeat(32),
            state_root: "cc".repeat(32),
            blue_score: 1,
            height: 1,
        };
        for valid_encoding in [true, false] {
            if !valid_encoding {
                header.state_root = "x".repeat(usize::from(u16::MAX) + 1);
            }
            let expected = pow_validation_result(&header);
            assert_eq!(expected.hash_hex.is_some(), valid_encoding);
            let mode = if valid_encoding {
                canonical_pow_engine().engine_name()
            } else {
                "preimage-rejected"
            };
            let hash = post_pow_hash_header(Json(PowHashHeaderRequest {
                header: header.clone(),
            }))
            .await
            .0
            .data
            .unwrap();
            let check = post_pow_check_header(Json(PowCheckHeaderRequest {
                header: header.clone(),
            }))
            .await
            .0
            .data
            .unwrap();
            assert_eq!(hash.declared_algorithm, expected.algorithm);
            assert_eq!(check.declared_algorithm, expected.algorithm);
            assert_eq!(hash.effective_hash_mode, mode);
            assert_eq!(check.effective_mode, mode);
            assert_eq!(hash.hash_hex, expected.hash_hex.unwrap_or_default());
            assert_eq!(check.hash_hex, hash.hash_hex);
            assert_eq!(check.accepted, expected.accepted);
            assert_eq!(check.score_u64, expected.score_u64.unwrap_or_default());
            assert_eq!(check.target_u64, expected.target_u64);
        }
    }
}

use crate::api::ApiResponse;
use axum::Json;

#[derive(Debug, serde::Deserialize)]
pub struct PowHashHeaderRequest {
    pub header: pulsedag_core::BlockHeader,
}

#[derive(Debug, serde::Serialize)]
pub struct PowHashHeaderData {
    pub declared_algorithm: String,
    pub effective_hash_mode: String,
    pub preimage: String,
    pub hash_hex: String,
    pub notes: Vec<String>,
}

pub async fn post_pow_hash_header(
    Json(req): Json<PowHashHeaderRequest>,
) -> Json<ApiResponse<PowHashHeaderData>> {
    let preimage = pulsedag_core::pow_preimage_string(&req.header);
    let pow = pulsedag_core::pow_validation_result(&req.header);
    let engine = super::pow::evaluated_engine(pow.hash_hex.as_deref());
    let hash_hex = pow.hash_hex.unwrap_or_default();
    Json(ApiResponse::ok(PowHashHeaderData {
        declared_algorithm: pow.algorithm.to_string(),
        effective_hash_mode: engine.to_string(),
        preimage,
        hash_hex,
        notes: vec![
            "The preimage field is a debug rendering of the header material.".to_string(),
            "An empty digest means core rejected the header encoding before hashing.".to_string(),
        ],
    }))
}

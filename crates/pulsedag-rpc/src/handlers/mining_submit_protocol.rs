use std::{
    collections::BTreeMap,
    sync::{Mutex, OnceLock},
    time::Duration,
};

use crate::api::{ApiResponse, RpcStateLike, SubmitMinedBlockRequest};
use axum::{extract::State, Json};
use pulsedag_core::{
    accept_activated_v2_mined_block_atomically, accept_block_atomically,
    accept_monetary_v3_mined_block_atomically,
    drive_activated_v2_p2p_block_with_runtime_persistence,
    drive_monetary_v3_p2p_block_with_runtime_persistence, evaluate_pow_for_protocol,
    materialize_activated_v2_mining_overlay,
    materialize_activated_v2_mining_overlay_with_materializer,
    materialize_authoritative_pre_candidate_state_v3, materialize_authoritative_state_v3,
    pow_validation_result, preferred_tip_hash, resolve_pow_validation_path, AcceptSource,
    ActivatedV2P2pRuntimeOutcome, ActivatedV2P2pRuntimePersistence, AtomicBlockAcceptance, Block,
    BlockAcceptanceResult, ChainState, PowValidationPath, ProtocolActivationIdentity, PulseError,
    BLOCK_HEADER_VERSION_V1,
};
use tokio::time::timeout;

pub use super::mining_submit_legacy::MiningSubmitData;
use super::monetary_activation_guard::{
    ensure_legacy_mining_disabled_when_monetary_v3_active, MONETARY_V3_LEGACY_MINING_DISABLED,
};

const MAX_TEMPLATE_PROTOCOL_BINDINGS: usize = 4_096;
const SUBMIT_V2_CHAIN_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
struct BoundTemplateProtocol {
    identity: ProtocolActivationIdentity,
    fingerprint: String,
}

fn template_protocol_bindings() -> &'static Mutex<BTreeMap<String, BoundTemplateProtocol>> {
    static BINDINGS: OnceLock<Mutex<BTreeMap<String, BoundTemplateProtocol>>> = OnceLock::new();
    BINDINGS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MiningSubmitPowEvaluation {
    pub path: PowValidationPath,
    pub algorithm: String,
    pub accepted: bool,
    pub target_u64: u64,
    pub target_hex: String,
    pub hash_hex: Option<String>,
    pub score_u64: u64,
    pub rejection_code: Option<String>,
}

fn invalid_protocol(message: impl Into<String>) -> PulseError {
    PulseError::InvalidBlock(format!(
        "mining submit protocol identity: {}",
        message.into()
    ))
}

pub(crate) fn bind_template_protocol(
    template_id: String,
    identity: ProtocolActivationIdentity,
    fingerprint: String,
) -> Result<(), PulseError> {
    let expected = identity
        .fingerprint()
        .map_err(|error| invalid_protocol(format!("template identity is invalid: {error}")))?;
    if fingerprint != expected {
        return Err(invalid_protocol(format!(
            "template fingerprint mismatch: expected {expected}, got {fingerprint}"
        )));
    }

    let mut bindings = template_protocol_bindings().lock().map_err(|_| {
        PulseError::Internal("mining template protocol binding lock poisoned".into())
    })?;
    if !bindings.contains_key(&template_id) && bindings.len() >= MAX_TEMPLATE_PROTOCOL_BINDINGS {
        if let Some(oldest_key) = bindings.keys().next().cloned() {
            bindings.remove(&oldest_key);
        }
    }
    bindings.insert(
        template_id,
        BoundTemplateProtocol {
            identity,
            fingerprint,
        },
    );
    Ok(())
}

fn load_template_protocol(template_id: &str) -> Result<Option<BoundTemplateProtocol>, PulseError> {
    template_protocol_bindings()
        .lock()
        .map(|bindings| bindings.get(template_id).cloned())
        .map_err(|_| PulseError::Internal("mining template protocol binding lock poisoned".into()))
}

fn resolve_rpc_protocol_identity(
    p2p_identity: Option<ProtocolActivationIdentity>,
    durable_identity: Option<ProtocolActivationIdentity>,
) -> Result<Option<ProtocolActivationIdentity>, PulseError> {
    match (p2p_identity, durable_identity) {
        (Some(p2p), Some(durable)) if p2p != durable => Err(PulseError::Internal(format!(
            "RPC protocol identity mismatch between P2P capabilities and durable activation record: p2p={p2p:?} durable={durable:?}"
        ))),
        (Some(p2p), _) => Ok(Some(p2p)),
        (None, Some(durable)) => Ok(Some(durable)),
        (None, None) => Ok(None),
    }
}

pub(crate) fn rpc_protocol_identity<S: RpcStateLike>(
    state: &S,
) -> Result<Option<ProtocolActivationIdentity>, PulseError> {
    let p2p_identity = match state.p2p() {
        Some(p2p) => p2p
            .local_protocol_capabilities_v1()?
            .map(|capabilities| capabilities.protocol_identity),
        None => None,
    };
    let durable_identity = state
        .storage()
        .protocol_activation_record()?
        .map(|record| record.identity);
    resolve_rpc_protocol_identity(p2p_identity, durable_identity)
}

pub(crate) fn mining_submit_protocol_path(
    block: &Block,
    state: &ChainState,
    identity: Option<&ProtocolActivationIdentity>,
) -> Result<PowValidationPath, PulseError> {
    match identity {
        Some(identity) => {
            let path = resolve_pow_validation_path(identity, state)?;
            if block.header.version != identity.block_header_protocol_version {
                return Err(invalid_protocol(format!(
                    "identity requires block header version {}, got {}",
                    identity.block_header_protocol_version, block.header.version
                )));
            }
            Ok(path)
        }
        None => {
            if block.header.version != BLOCK_HEADER_VERSION_V1 {
                return Err(invalid_protocol(format!(
                    "explicit identity is required for block header version {}",
                    block.header.version
                )));
            }
            pulsedag_core::pow_protocol::resolve_legacy_pow_fallback(state)
        }
    }
}

pub(crate) fn validate_stored_template_protocol_identity(
    block: &Block,
    state: &ChainState,
    stored_identity: Option<&ProtocolActivationIdentity>,
    stored_fingerprint: Option<&str>,
    local_identity: Option<&ProtocolActivationIdentity>,
) -> Result<PowValidationPath, PulseError> {
    match (stored_identity, stored_fingerprint) {
        (None, None) => {
            let path = mining_submit_protocol_path(block, state, local_identity)?;
            if path != PowValidationPath::LegacyV1 {
                return Err(invalid_protocol(
                    "historical template without identity cannot authorize activated-v2 submit",
                ));
            }
            Ok(path)
        }
        (Some(_), None) => Err(invalid_protocol(
            "stored template identity is missing protocol_identity_fingerprint",
        )),
        (None, Some(_)) => Err(invalid_protocol(
            "stored template protocol_identity_fingerprint is present without identity",
        )),
        (Some(stored_identity), Some(stored_fingerprint)) => {
            let expected_fingerprint = stored_identity.fingerprint().map_err(|error| {
                invalid_protocol(format!("stored identity is invalid: {error}"))
            })?;
            if stored_fingerprint != expected_fingerprint {
                return Err(invalid_protocol(format!(
                    "stored template fingerprint mismatch: expected {expected_fingerprint}, got {stored_fingerprint}"
                )));
            }

            let stored_path = mining_submit_protocol_path(block, state, Some(stored_identity))?;
            match local_identity {
                Some(local_identity) if local_identity != stored_identity => {
                    return Err(invalid_protocol(
                        "stored template identity does not match current local protocol identity",
                    ));
                }
                None if stored_path == PowValidationPath::ActivatedV2 => {
                    return Err(invalid_protocol(
                        "activated-v2 stored template requires explicit current local protocol identity",
                    ));
                }
                None => {
                    let expected_legacy = ProtocolActivationIdentity::legacy_from_state(state);
                    if stored_identity != &expected_legacy {
                        return Err(invalid_protocol(
                            "stored legacy template identity does not match current chain identity",
                        ));
                    }
                }
                Some(_) => {}
            }

            let local_path = mining_submit_protocol_path(block, state, local_identity)?;
            if local_path != stored_path {
                return Err(invalid_protocol(
                    "stored template and local protocol identities select different submit paths",
                ));
            }
            Ok(stored_path)
        }
    }
}

pub(crate) fn evaluate_mining_submit_pow(
    block: &Block,
    state: &ChainState,
    identity: Option<&ProtocolActivationIdentity>,
) -> Result<MiningSubmitPowEvaluation, PulseError> {
    let path = mining_submit_protocol_path(block, state, identity)?;
    match path {
        PowValidationPath::LegacyV1 => {
            let pow = pow_validation_result(&block.header);
            Ok(MiningSubmitPowEvaluation {
                path,
                algorithm: pow.algorithm.to_string(),
                accepted: pow.accepted,
                target_u64: pow.target_u64,
                target_hex: pow.target_hex,
                hash_hex: pow.hash_hex,
                score_u64: pow.score_u64.unwrap_or(0),
                rejection_code: pow.rejection_code.map(str::to_string),
            })
        }
        PowValidationPath::ActivatedV2 => {
            let identity = identity.expect("activated-v2 path requires explicit identity");
            let attempt = evaluate_pow_for_protocol(&block.header, state, identity)?;
            let accepted = attempt.comparison.accepted();
            Ok(MiningSubmitPowEvaluation {
                path,
                algorithm: pulsedag_core::selected_pow_name().to_string(),
                accepted,
                target_u64: attempt.material.target.target_u64,
                target_hex: attempt.material.target.target_hex,
                hash_hex: Some(attempt.final_hash.hash_hex),
                score_u64: attempt.final_hash.score_u64,
                rejection_code: (!accepted).then(|| "score_above_target".to_string()),
            })
        }
    }
}

pub(crate) fn accept_mined_block_for_protocol<FPersist>(
    block: Block,
    state: &mut ChainState,
    identity: Option<&ProtocolActivationIdentity>,
    persist: FPersist,
) -> Result<AtomicBlockAcceptance, PulseError>
where
    FPersist: FnMut(&Block, &ChainState) -> Result<(), PulseError>,
{
    match mining_submit_protocol_path(&block, state, identity)? {
        PowValidationPath::LegacyV1 => {
            accept_block_atomically(block, state, AcceptSource::Rpc, persist, |_block| Ok(()))
        }
        PowValidationPath::ActivatedV2 => accept_activated_v2_mined_block_atomically(
            block,
            state,
            AcceptSource::Rpc,
            identity.expect("activated-v2 path requires explicit identity"),
            persist,
            |_block| Ok(()),
        ),
    }
}

fn response_data(
    req: &SubmitMinedBlockRequest,
    accepted: bool,
    reason_code: &str,
    reason: String,
    pow: Option<&MiningSubmitPowEvaluation>,
    selected_tip: Option<String>,
) -> MiningSubmitData {
    let duplicate = reason_code == "duplicate_block";
    MiningSubmitData {
        accepted,
        reason: reason.clone(),
        block_hash: Some(req.block.hash.clone()),
        block_id: accepted.then(|| req.block.hash.clone()),
        height: Some(req.block.header.height),
        pow_algorithm: pow
            .map(|pow| pow.algorithm.clone())
            .unwrap_or_else(|| pulsedag_core::selected_pow_name().to_string()),
        pow_accepted: pow.is_some_and(|pow| pow.accepted),
        pow_accepted_dev: pow.is_some_and(|pow| pow.accepted),
        protocol_version: super::mining_template::MINING_PROTOCOL_VERSION,
        target_u64: pow.map(|pow| pow.target_u64).unwrap_or(0),
        target_hex: pow
            .map(|pow| pow.target_hex.clone())
            .unwrap_or_else(|| format!("{:064x}", 0_u64)),
        pow_hash: pow.and_then(|pow| pow.hash_hex.clone()),
        template_id: req.template_id.clone(),
        invalid_pow: reason_code == "invalid_pow",
        stale: false,
        duplicate,
        stale_template: false,
        reason_code: reason_code.to_string(),
        selected_tip,
        adopted_orphans: 0,
        pow_hash_score_u64: pow.map(|pow| pow.score_u64).unwrap_or(0),
        pow_rejection_code: pow.and_then(|pow| pow.rejection_code.clone()),
        pow_rejection_reason: (!accepted).then_some(reason),
    }
}

fn rejected_response(
    req: &SubmitMinedBlockRequest,
    reason_code: &str,
    reason: impl Into<String>,
    pow: Option<&MiningSubmitPowEvaluation>,
) -> Json<ApiResponse<MiningSubmitData>> {
    let reason = reason.into();
    Json(ApiResponse::ok(response_data(
        req,
        false,
        reason_code,
        reason,
        pow,
        None,
    )))
}

fn acceptance_reason(result: &BlockAcceptanceResult) -> (&'static str, String) {
    match result {
        BlockAcceptanceResult::Accepted => ("accepted", "accepted".to_string()),
        BlockAcceptanceResult::Duplicate => ("duplicate_block", "duplicate block".to_string()),
        BlockAcceptanceResult::InvalidPow => ("invalid_pow", "invalid proof of work".to_string()),
        BlockAcceptanceResult::MissingParent => (
            "missing_parent",
            "submitted block has a missing parent".to_string(),
        ),
        BlockAcceptanceResult::InvalidTransaction => (
            "invalid_transaction",
            "submitted block contains an invalid transaction".to_string(),
        ),
        BlockAcceptanceResult::Malformed => ("malformed", "malformed block".to_string()),
        BlockAcceptanceResult::Rejected(reason) => ("rejected", reason.clone()),
    }
}

async fn post_activated_v2_mining_submit<S: RpcStateLike>(
    state: S,
    req: SubmitMinedBlockRequest,
) -> Json<ApiResponse<MiningSubmitData>> {
    let Some(template_id) = req.template_id.as_deref() else {
        return rejected_response(
            &req,
            "missing_template_id",
            "activated-v2 mining submit requires template_id",
            None,
        );
    };

    let binding = match load_template_protocol(template_id) {
        Ok(Some(binding)) => binding,
        Ok(None) => {
            return rejected_response(
                &req,
                "unknown_template_protocol",
                "template has no protocol identity binding; refresh template before submit",
                None,
            );
        }
        Err(error) => {
            return rejected_response(
                &req,
                "protocol_identity_unavailable",
                error.to_string(),
                None,
            );
        }
    };

    let local_identity = match rpc_protocol_identity(&state) {
        Ok(Some(identity)) => identity,
        Ok(None) => {
            return rejected_response(
                &req,
                "protocol_identity_unavailable",
                "activated-v2 mining submit requires explicit local protocol identity",
                None,
            );
        }
        Err(error) => {
            return rejected_response(
                &req,
                "protocol_identity_unavailable",
                error.to_string(),
                None,
            );
        }
    };

    let chain_handle = state.chain();
    let mut chain = match timeout(SUBMIT_V2_CHAIN_WRITE_TIMEOUT, chain_handle.write()).await {
        Ok(chain) => chain,
        Err(_) => {
            return rejected_response(
                &req,
                "submit_busy",
                "activated-v2 mining submit could not acquire the chain write lock within the bounded timeout",
                None,
            );
        }
    };

    let storage = state.storage();
    let monetary_activation = match storage.protocol_monetary_activation_record() {
        Ok(record) => record,
        Err(error) => {
            return rejected_response(
                &req,
                "storage_rejected",
                format!("v3 monetary activation sidecar is invalid: {error}"),
                None,
            );
        }
    };
    if let Some(record) = monetary_activation.as_ref() {
        if record.identity != local_identity {
            return rejected_response(
                &req,
                "protocol_mismatch",
                "v3 monetary activation identity does not match the local protocol identity",
                None,
            );
        }
        if record.reward_finality_policy_version != pulsedag_core::REWARD_FINALITY_POLICY_VERSION_V3
        {
            return rejected_response(
                &req,
                "protocol_mismatch",
                format!(
                    "unsupported v3 reward-finality policy {}; implemented live policy is {}",
                    record.reward_finality_policy_version,
                    pulsedag_core::REWARD_FINALITY_POLICY_VERSION_V3
                ),
                None,
            );
        }
        if chain.contracts.config.enabled {
            return rejected_response(
                &req,
                "protocol_mismatch",
                "PulseDAG 1.0.0 protocol-v3 monetary activation requires smart-contract execution to remain inactive",
                None,
            );
        }
    }

    let durable_runtime_snapshot = if let Some(record) = monetary_activation.as_ref() {
        storage.load_monetary_v3_p2p_runtime_snapshot(
            &local_identity,
            &record.monetary_cadence_segments,
            &record.reward_finality_policy_version,
        )
    } else {
        storage.load_activated_v2_p2p_runtime_snapshot(&local_identity)
    };
    let (durable_chain, mut activated_v2_runtime) = match durable_runtime_snapshot {
        Ok(snapshot) => snapshot,
        Err(error) => {
            return rejected_response(
                &req,
                "storage_rejected",
                format!("activated runtime sidecar is unavailable or invalid: {error}"),
                None,
            );
        }
    };
    if durable_chain.chain_state_generation != chain.chain_state_generation
        || durable_chain.dag.best_height != chain.dag.best_height
        || preferred_tip_hash(&durable_chain) != preferred_tip_hash(&chain)
    {
        return rejected_response(
            &req,
            "storage_rejected",
            "activated-v2 durable runtime snapshot does not match the current in-memory chain state",
            None,
        );
    }

    let path = match validate_stored_template_protocol_identity(
        &req.block,
        &chain,
        Some(&binding.identity),
        Some(&binding.fingerprint),
        Some(&local_identity),
    ) {
        Ok(path) => path,
        Err(error) => {
            return rejected_response(&req, "protocol_mismatch", error.to_string(), None);
        }
    };
    if path != PowValidationPath::ActivatedV2 {
        return rejected_response(
            &req,
            "protocol_mismatch",
            "non-v1 submit did not resolve to activated-v2 protocol path",
            None,
        );
    }

    let staged_parent_context = req
        .block
        .header
        .parents
        .iter()
        .any(|parent| activated_v2_runtime.staging().contains(parent));
    let pow_chain = if staged_parent_context {
        let overlay = if let Some(record) = monetary_activation.as_ref() {
            materialize_activated_v2_mining_overlay_with_materializer(
                &chain,
                activated_v2_runtime.staging(),
                &local_identity,
                &|prepared: &ChainState| {
                    materialize_authoritative_state_v3(prepared, &record.monetary_cadence_segments)
                },
                &|context: &ChainState, candidate_hash: &pulsedag_core::Hash| {
                    materialize_authoritative_pre_candidate_state_v3(
                        context,
                        candidate_hash,
                        &record.monetary_cadence_segments,
                    )
                },
            )
        } else {
            materialize_activated_v2_mining_overlay(
                &chain,
                activated_v2_runtime.staging(),
                &local_identity,
            )
        };
        match overlay {
            Ok(overlay) => overlay,
            Err(error) => {
                return rejected_response(
                    &req,
                    "validation_rejected",
                    format!("cannot reconstruct staged mining overlay for submit: {error}"),
                    None,
                );
            }
        }
    } else {
        chain.clone()
    };
    let pow = match evaluate_mining_submit_pow(&req.block, &pow_chain, Some(&local_identity)) {
        Ok(pow) => pow,
        Err(error) => {
            return rejected_response(&req, "protocol_mismatch", error.to_string(), None);
        }
    };
    if !pow.accepted {
        return rejected_response(
            &req,
            "invalid_pow",
            format!(
                "submitted block does not satisfy {} policy: reason_code={} score={} target={} difficulty={} height={} nonce={}",
                pow.algorithm,
                pow.rejection_code.as_deref().unwrap_or("score_above_target"),
                pow.score_u64,
                pow.target_u64,
                req.block.header.difficulty,
                req.block.header.height,
                req.block.header.nonce
            ),
            Some(&pow),
        );
    }

    if staged_parent_context {
        let drive_result = if let Some(record) = monetary_activation.as_ref() {
            drive_monetary_v3_p2p_block_with_runtime_persistence(
                req.block.clone(),
                &mut chain,
                &mut activated_v2_runtime,
                &local_identity,
                &record.monetary_cadence_segments,
                |state, durable_runtime| {
                    storage.persist_monetary_v3_p2p_runtime_snapshot(
                        &local_identity,
                        &record.monetary_cadence_segments,
                        &record.reward_finality_policy_version,
                        state,
                        durable_runtime,
                    )
                },
                |candidate, committed_chain, durable_runtime| {
                    storage.persist_monetary_v3_p2p_block_and_runtime(
                        candidate,
                        &local_identity,
                        &record.monetary_cadence_segments,
                        &record.reward_finality_policy_version,
                        committed_chain,
                        durable_runtime,
                    )
                },
                |bundle, committed_chain, durable_runtime| {
                    storage.persist_monetary_v3_p2p_blocks_and_runtime(
                        bundle,
                        &local_identity,
                        &record.monetary_cadence_segments,
                        &record.reward_finality_policy_version,
                        committed_chain,
                        durable_runtime,
                    )
                },
                |_block| Ok(()),
            )
        } else {
            drive_activated_v2_p2p_block_with_runtime_persistence(
                req.block.clone(),
                &mut chain,
                &mut activated_v2_runtime,
                &local_identity,
                ActivatedV2P2pRuntimePersistence::new(
                    |state: &ChainState, durable_runtime: &pulsedag_core::ActivatedV2P2pRuntime| {
                        storage.persist_activated_v2_p2p_runtime_snapshot(
                            &local_identity,
                            state,
                            durable_runtime,
                        )
                    },
                    |candidate: &Block,
                     committed_chain: &ChainState,
                     durable_runtime: &pulsedag_core::ActivatedV2P2pRuntime| {
                        storage.persist_activated_v2_p2p_block_and_runtime(
                            candidate,
                            &local_identity,
                            committed_chain,
                            durable_runtime,
                        )
                    },
                    |bundle: &[Block],
                     committed_chain: &ChainState,
                     durable_runtime: &pulsedag_core::ActivatedV2P2pRuntime| {
                        storage.persist_activated_v2_p2p_blocks_and_runtime(
                            bundle,
                            &local_identity,
                            committed_chain,
                            durable_runtime,
                        )
                    },
                ),
                |_block| Ok(()),
            )
        };

        let drive = match drive_result {
            Ok(drive) => drive,
            Err(error) => {
                let reason_code = if matches!(&error, PulseError::StorageError(_)) {
                    "storage_rejected"
                } else {
                    "validation_rejected"
                };
                return rejected_response(&req, reason_code, error.to_string(), Some(&pow));
            }
        };
        let submitted_committed = chain.dag.blocks.contains_key(&req.block.hash)
            && matches!(
                drive.primary,
                ActivatedV2P2pRuntimeOutcome::Accepted { .. }
                    | ActivatedV2P2pRuntimeOutcome::Promoted { .. }
            );
        if !submitted_committed {
            return rejected_response(
                &req,
                "validation_rejected",
                "staged-parent mining submit did not commit the submitted merge anchor",
                Some(&pow),
            );
        }

        let selected_tip = preferred_tip_hash(&chain);
        drop(chain);
        if let Some(p2p) = state.p2p() {
            let _ = p2p.broadcast_block(&req.block);
        }
        return Json(ApiResponse::ok(response_data(
            &req,
            true,
            "accepted",
            "accepted".to_string(),
            Some(&pow),
            selected_tip,
        )));
    }

    let acceptance_result = if let Some(record) = monetary_activation.as_ref() {
        accept_monetary_v3_mined_block_atomically(
            req.block.clone(),
            &mut chain,
            AcceptSource::Rpc,
            &local_identity,
            &record.monetary_cadence_segments,
            |block, committed_chain| {
                storage.persist_monetary_v3_p2p_block_and_runtime(
                    block,
                    &local_identity,
                    &record.monetary_cadence_segments,
                    &record.reward_finality_policy_version,
                    committed_chain,
                    &activated_v2_runtime,
                )
            },
            |_block| Ok(()),
        )
    } else {
        accept_mined_block_for_protocol(
            req.block.clone(),
            &mut chain,
            Some(&local_identity),
            |block, committed_chain| {
                storage.persist_activated_v2_p2p_block_and_runtime(
                    block,
                    &local_identity,
                    committed_chain,
                    &activated_v2_runtime,
                )
            },
        )
    };
    let acceptance = match acceptance_result {
        Ok(acceptance) => acceptance,
        Err(error) => {
            let reason_code = if matches!(&error, PulseError::StorageError(_)) {
                "storage_rejected"
            } else {
                "validation_rejected"
            };
            return rejected_response(&req, reason_code, error.to_string(), Some(&pow));
        }
    };

    if acceptance.result.is_accepted() {
        let selected_tip = preferred_tip_hash(&chain);
        drop(chain);
        if let Some(p2p) = state.p2p() {
            let _ = p2p.broadcast_block(&req.block);
        }
        return Json(ApiResponse::ok(response_data(
            &req,
            true,
            "accepted",
            "accepted".to_string(),
            Some(&pow),
            selected_tip,
        )));
    }

    let (reason_code, reason) = acceptance_reason(&acceptance.result);
    rejected_response(&req, reason_code, reason, Some(&pow))
}

pub async fn post_mining_submit<S: RpcStateLike>(
    State(state): State<S>,
    Json(req): Json<SubmitMinedBlockRequest>,
) -> Json<ApiResponse<MiningSubmitData>> {
    if req.block.header.version == BLOCK_HEADER_VERSION_V1 {
        if let Err(error) = ensure_legacy_mining_disabled_when_monetary_v3_active(
            &state,
            "/mining/submit legacy-v1 fallback",
        ) {
            return rejected_response(
                &req,
                "protocol_mismatch",
                format!("{MONETARY_V3_LEGACY_MINING_DISABLED}: {error}"),
                None,
            );
        }
        return super::mining_submit_legacy::post_mining_submit(State(state), Json(req)).await;
    }
    post_activated_v2_mining_submit(state, req).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulsedag_core::{
        build_activated_v2_mining_template, compute_block_hash_v2, current_ts,
        genesis::init_chain_state, validate_pow_for_protocol, ActivatedV2MiningTemplateSpec,
        ProtocolConsensusMode, GHOSTDAG_V1_ORDERING_VERSION,
    };

    fn activated_identity(state: &ChainState) -> ProtocolActivationIdentity {
        ProtocolActivationIdentity::activated_v2(
            state.chain_id.clone(),
            state.dag.genesis_hash.clone(),
            GHOSTDAG_V1_ORDERING_VERSION,
        )
    }

    #[test]
    fn pulsehash_reservations_reject_submits_even_without_identity() {
        let state = init_chain_state(pulsedag_core::pow_v3::K32_SETTLEMENT_CHAIN.to_owned());
        let mut block = state.dag.blocks[&state.dag.genesis_hash].clone();
        let legacy = ProtocolActivationIdentity::legacy_from_state(&state);
        let v2 = activated_identity(&state);
        for identity in [None, Some(&legacy), Some(&v2)] {
            block.header.version = identity.unwrap_or(&legacy).block_header_protocol_version;
            let err = mining_submit_protocol_path(&block, &state, identity).unwrap_err();
            assert!(err.to_string().contains("PulseHash"));
        }
    }

    #[test]
    fn template_protocol_binding_is_canonical_and_bounded() {
        let state = init_chain_state("task28-rpc-mining-binding".to_string());
        let identity = ProtocolActivationIdentity::legacy_from_state(&state);
        let fingerprint = identity.fingerprint().unwrap();
        let template_id = "task28-binding-template".to_string();

        bind_template_protocol(template_id.clone(), identity.clone(), fingerprint.clone()).unwrap();
        let stored = load_template_protocol(&template_id).unwrap().unwrap();
        assert_eq!(stored.identity, identity);
        assert_eq!(stored.fingerprint, fingerprint);
        assert!(bind_template_protocol(template_id, stored.identity, "00".to_string()).is_err());
    }

    #[test]
    fn v2_submit_without_identity_fails_before_pow_evaluation() {
        let state = init_chain_state("task28-rpc-mining-submit".to_string());
        let mut block = state
            .dag
            .blocks
            .get(&state.dag.genesis_hash)
            .cloned()
            .unwrap();
        block.header.version = 2;

        let error = evaluate_mining_submit_pow(&block, &state, None).unwrap_err();
        assert!(error.to_string().contains("explicit identity is required"));
    }

    #[test]
    fn historical_template_without_identity_remains_legacy_only() {
        let state = init_chain_state("task28-rpc-mining-submit".to_string());
        let block = state
            .dag
            .blocks
            .get(&state.dag.genesis_hash)
            .cloned()
            .unwrap();

        assert_eq!(
            validate_stored_template_protocol_identity(&block, &state, None, None, None).unwrap(),
            PowValidationPath::LegacyV1
        );
    }

    #[test]
    fn stored_identity_requires_matching_fingerprint_and_local_identity() {
        let state = init_chain_state("task28-rpc-mining-submit-v2".to_string());
        let identity = activated_identity(&state);
        let fingerprint = identity.fingerprint().unwrap();
        let mut block = state
            .dag
            .blocks
            .get(&state.dag.genesis_hash)
            .cloned()
            .unwrap();
        block.header.version = 2;

        assert!(validate_stored_template_protocol_identity(
            &block,
            &state,
            Some(&identity),
            Some("00"),
            Some(&identity),
        )
        .is_err());
        assert!(validate_stored_template_protocol_identity(
            &block,
            &state,
            Some(&identity),
            Some(&fingerprint),
            None,
        )
        .is_err());
        assert_eq!(
            validate_stored_template_protocol_identity(
                &block,
                &state,
                Some(&identity),
                Some(&fingerprint),
                Some(&identity),
            )
            .unwrap(),
            PowValidationPath::ActivatedV2
        );
    }

    #[test]
    fn mixed_local_protocol_tuple_fails_closed() {
        let state = init_chain_state("task28-rpc-mining-submit".to_string());
        let block = state
            .dag
            .blocks
            .get(&state.dag.genesis_hash)
            .cloned()
            .unwrap();
        let mut identity = ProtocolActivationIdentity::legacy_from_state(&state);
        identity.consensus_mode = ProtocolConsensusMode::GhostdagV1;

        assert!(evaluate_mining_submit_pow(&block, &state, Some(&identity)).is_err());
    }

    #[test]
    fn activated_v2_selector_commits_through_mining_specific_boundary() {
        let mut state = init_chain_state("task28-rpc-mining-submit-v2".to_string());
        let identity = activated_identity(&state);
        let template = build_activated_v2_mining_template(
            &state,
            &identity,
            ActivatedV2MiningTemplateSpec {
                miner_address: "pulse1task28rpcminer".to_string(),
                timestamp: current_ts(),
                coinbase_nonce: 17,
                transactions: Vec::new(),
            },
        )
        .unwrap();
        let mut block = template.block;
        for nonce in 0..=200_000_u64 {
            block.header.nonce = nonce;
            block.hash = compute_block_hash_v2(&block.header, &identity.chain_id).unwrap();
            if validate_pow_for_protocol(&block.header, &state, &identity).is_ok() {
                break;
            }
        }
        assert!(validate_pow_for_protocol(&block.header, &state, &identity).is_ok());

        let pow = evaluate_mining_submit_pow(&block, &state, Some(&identity)).unwrap();
        assert_eq!(pow.path, PowValidationPath::ActivatedV2);
        assert!(pow.accepted);

        let expected_hash = block.hash.clone();
        let mut persisted = false;
        let acceptance = accept_mined_block_for_protocol(
            block,
            &mut state,
            Some(&identity),
            |persisted_block, persisted_state| {
                persisted = true;
                assert_eq!(persisted_block.hash, expected_hash);
                assert!(persisted_state.dag.blocks.contains_key(&expected_hash));
                Ok(())
            },
        )
        .unwrap();

        assert!(acceptance.result.is_accepted());
        assert!(persisted);
        assert!(state.dag.blocks.contains_key(&expected_hash));
    }

    #[test]
    fn rpc_identity_falls_back_to_durable_activation_without_p2p() {
        let state = init_chain_state("task31-rpc-durable-identity".to_string());
        let identity = activated_identity(&state);
        assert_eq!(
            resolve_rpc_protocol_identity(None, Some(identity.clone())).unwrap(),
            Some(identity)
        );
    }

    #[test]
    fn rpc_identity_rejects_p2p_and_durable_mismatch() {
        let state = init_chain_state("task31-rpc-identity-mismatch".to_string());
        let legacy = ProtocolActivationIdentity::legacy_from_state(&state);
        let activated = activated_identity(&state);
        assert!(resolve_rpc_protocol_identity(Some(legacy), Some(activated)).is_err());
    }

    #[test]
    fn activated_v2_mined_block_persistence_keeps_runtime_sidecar_restartable() {
        let path = std::env::temp_dir().join(format!(
            "pulsedag-task31-mined-v2-sidecar-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let storage = pulsedag_storage::Storage::open(path.to_str().unwrap()).unwrap();
        let mut state =
            pulsedag_core::genesis_v2::init_chain_state_v2("task31-mined-v2-sidecar".to_string())
                .unwrap();
        let identity = activated_identity(&state);
        let runtime = pulsedag_core::ActivatedV2P2pRuntime::default();
        storage
            .persist_activated_v2_p2p_runtime_snapshot(&identity, &state, &runtime)
            .unwrap();

        let template = build_activated_v2_mining_template(
            &state,
            &identity,
            ActivatedV2MiningTemplateSpec {
                miner_address: "pulse1task31rpcminer".to_string(),
                timestamp: current_ts(),
                coinbase_nonce: 31,
                transactions: Vec::new(),
            },
        )
        .unwrap();
        let mut block = template.block;
        for nonce in 0..=200_000_u64 {
            block.header.nonce = nonce;
            block.hash = compute_block_hash_v2(&block.header, &identity.chain_id).unwrap();
            if validate_pow_for_protocol(&block.header, &state, &identity).is_ok() {
                break;
            }
        }
        assert!(validate_pow_for_protocol(&block.header, &state, &identity).is_ok());
        let accepted_hash = block.hash.clone();

        let acceptance = accept_mined_block_for_protocol(
            block,
            &mut state,
            Some(&identity),
            |persisted_block, committed_state| {
                storage.persist_activated_v2_p2p_block_and_runtime(
                    persisted_block,
                    &identity,
                    committed_state,
                    &runtime,
                )
            },
        )
        .unwrap();
        assert!(acceptance.result.is_accepted());

        let (restored, restored_runtime) = storage
            .load_activated_v2_p2p_runtime_snapshot(&identity)
            .unwrap();
        assert_eq!(
            restored.chain_state_generation,
            state.chain_state_generation
        );
        assert!(restored.dag.blocks.contains_key(&accepted_hash));
        assert!(restored_runtime.pending_is_empty());
        assert!(restored_runtime.staging().is_empty());

        drop(storage);
        let _ = std::fs::remove_dir_all(path);
    }
}

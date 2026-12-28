//! HTTP mapping of [`Gd08WorkRpc`]. It opens no socket, and no application mounts it.
//!
//! `GET /` returns work and `POST /` takes a job ID and a nonce. There is no
//! authentication: whoever mounts it must keep it on the loopback interface.

use std::sync::Arc;

use axum::{
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use pulsedag_core::{block_envelope_v3::BlockEnvelopeV3, types::Transaction};

use super::{Gd08WorkError, Gd08WorkRpc};
use crate::pulsehash_d8_study::PulseHashD8NonceSubmission;

/// What the node adds to the work service.
pub trait Gd08WorkHost: Send + Sync + 'static {
    fn now_ns(&self) -> u64;
    /// The body for a block at this height, reward claim first.
    fn transactions(&self, height: u64) -> Result<Vec<Transaction>, String>;
    /// `block` was mined here and is on disk, ready to relay. Calls may overlap, so a
    /// block can be reported before its parent.
    fn published(&self, block: &BlockEnvelopeV3);
}

struct Service<H> {
    rpc: Arc<Gd08WorkRpc<'static>>,
    host: Arc<H>,
}

/// A request outlives its connection: when a worker dies in the middle of one, its block
/// is still written, possibly after the HTTP server has stopped. Before the journal is
/// reopened, wait until `rpc` has no other owner.
pub fn gd08_work_router<H: Gd08WorkHost>(rpc: Arc<Gd08WorkRpc<'static>>, host: Arc<H>) -> Router {
    Router::new()
        .route("/", get(work::<H>).post(submit::<H>))
        .layer(DefaultBodyLimit::max(512))
        .with_state(Arc::new(Service { rpc, host }))
}

async fn work<H: Gd08WorkHost>(State(service): State<Arc<Service<H>>>) -> Response {
    blocking(move || {
        let host = &service.host;
        service
            .rpc
            .work(host.now_ns(), |height| host.transactions(height))
            .map(|work| Json(work).into_response())
    })
    .await
}

async fn submit<H: Gd08WorkHost>(
    State(service): State<Arc<Service<H>>>,
    Json(input): Json<PulseHashD8NonceSubmission>,
) -> Response {
    blocking(move || {
        let solution = service.rpc.submit(&input)?;
        if !solution.repeated {
            service.host.published(&solution.block);
        }
        Ok((StatusCode::CREATED, solution.block.hash).into_response())
    })
    .await
}

/// Proof checks and disk writes stay off the async workers.
async fn blocking(
    run: impl FnOnce() -> Result<Response, Gd08WorkError> + Send + 'static,
) -> Response {
    match tokio::task::spawn_blocking(run).await {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => error.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

impl IntoResponse for Gd08WorkError {
    fn into_response(self) -> Response {
        match self {
            Self::Stale => StatusCode::CONFLICT.into_response(),
            Self::InvalidProof => StatusCode::UNPROCESSABLE_ENTITY.into_response(),
            // The worker only chose a nonce, so a refused block is the node's fault.
            Self::Rejected(reason) => (StatusCode::INTERNAL_SERVER_ERROR, reason).into_response(),
            Self::Unavailable(reason) => (StatusCode::SERVICE_UNAVAILABLE, reason).into_response(),
        }
    }
}

//! HTTP mapping of [`Gd08WorkRpc`]. It opens no socket. Only the gated study node of
//! `pulsedagd` mounts it.
//!
//! `GET /` returns work and `POST /` takes a job ID and a nonce. A node also answers
//! wallets: `GET /status`, `GET /coins/{address}` and `POST /spends` with the canonical
//! transaction bytes. There is no authentication: whoever mounts it must keep it on the
//! loopback interface.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use pulsedag_core::{
    block_envelope_v3::BlockEnvelopeV3,
    hybrid_mempool_v3::{
        AttemptedAuthorizationBudgetV3, DormantHybridMempoolAdmissionV3 as Admission,
        DormantHybridMempoolRejectV3 as Refusal,
    },
    tx_v3_bin::{transaction_v3_bin_len, MAX_INPUTS_V3_BIN, MAX_OUTPUTS_V3_BIN},
    types::Transaction,
};

use super::{Gd08AdmissionError, Gd08WorkError, Gd08WorkRpc};
use crate::pulsehash_d8_study::PulseHashD8NonceSubmission;

/// What the node adds to the work service.
pub trait Gd08WorkHost: Send + Sync + 'static {
    fn now_ns(&self) -> u64;
    /// The reward claim for a block at this height.
    fn claim(&self, height: u64) -> Result<Transaction, String>;
    /// Whether new work makes sense now, or why not. Open jobs can always be solved.
    fn ready(&self) -> Result<(), String> {
        Ok(())
    }
    /// `block` was mined here and is on disk, ready to relay. Calls may overlap, so a
    /// block can be reported before its parent.
    fn published(&self, block: &BlockEnvelopeV3);
    /// A wallet's spend was new and is held here, ready to relay.
    fn admitted(&self) {}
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

/// Signature checks spent on submitted spends per window. A full block needs 128.
const CHECKS_PER_WINDOW: u64 = 512;
const WINDOW: Duration = Duration::from_secs(1);
/// Coins listed for one address. The totals always cover all of them.
const MAX_LISTED_COINS: usize = 1_000;
const SPEND_TYPE: &str = "application/octet-stream";

struct Wallets<H> {
    rpc: Arc<Gd08WorkRpc<'static>>,
    host: Arc<H>,
    window: Mutex<(Instant, AttemptedAuthorizationBudgetV3)>,
}

/// The mining routes plus the ones a local wallet needs. Requests must name a loopback
/// host, so that a web page cannot reach the node through a rebound DNS name.
pub fn gd08_node_router<H: Gd08WorkHost>(rpc: Arc<Gd08WorkRpc<'static>>, host: Arc<H>) -> Router {
    let wallets = Arc::new(Wallets {
        rpc: rpc.clone(),
        host: host.clone(),
        window: Mutex::new((
            Instant::now(),
            AttemptedAuthorizationBudgetV3::new(CHECKS_PER_WINDOW),
        )),
    });
    let largest = transaction_v3_bin_len(
        usize::from(MAX_INPUTS_V3_BIN),
        usize::from(MAX_OUTPUTS_V3_BIN),
    )
    .unwrap_or(0);
    Router::new()
        .route("/status", get(status::<H>))
        .route("/coins/:address", get(coins::<H>))
        .route("/spends", post(spend::<H>))
        .layer(DefaultBodyLimit::max(largest))
        .with_state(wallets)
        .merge(gd08_work_router(rpc, host))
        .layer(middleware::from_fn(loopback_host))
}

async fn loopback_host(request: Request, next: Next) -> Response {
    let named = request.headers().get(header::HOST);
    if named
        .and_then(|host| host.to_str().ok())
        .is_some_and(names_loopback)
    {
        next.run(request).await
    } else {
        StatusCode::FORBIDDEN.into_response()
    }
}

fn names_loopback(host: &str) -> bool {
    use std::net::{IpAddr, SocketAddr};

    host.parse::<SocketAddr>()
        .map(|address| address.ip())
        .or_else(|_| host.parse::<IpAddr>())
        .is_ok_and(|ip| ip.is_loopback())
}

async fn status<H: Gd08WorkHost>(State(wallets): State<Arc<Wallets<H>>>) -> Response {
    blocking(move || {
        let base = wallets.rpc.journal().base()?;
        Ok(Json(serde_json::json!({
            "chain_id": wallets.rpc.journal().binding().chain_id(),
            "genesis": hex::encode(wallets.rpc.journal().binding().genesis_hash()),
            "generation": base.generation,
            "tip": base.tip,
            "score": base.totals.score,
            "issued": base.totals.issued,
            "reserved": base.totals.reserved,
            "balance": base.totals.balance,
            "fees": base.totals.fees,
            "pending_spends": wallets.rpc.pending()?,
        }))
        .into_response())
    })
    .await
}

/// Spendable coins only: a reward appears here once it is mature.
async fn coins<H: Gd08WorkHost>(
    State(wallets): State<Arc<Wallets<H>>>,
    Path(address): Path<String>,
) -> Response {
    blocking(move || {
        let (generation, count, total, listed) =
            wallets.rpc.journal().read_ledger(|generation, ledger| {
                let owned = || {
                    ledger
                        .live()
                        .values()
                        .filter(|coin| coin.address == address)
                };
                // The whole supply fits in u64.
                let total: u64 = owned().map(|coin| coin.amount).sum();
                let listed: Vec<_> = owned().take(MAX_LISTED_COINS).cloned().collect();
                (generation, owned().count(), total, listed)
            })?;
        Ok(Json(serde_json::json!({
            "generation": generation,
            "count": count,
            "total": total,
            "coins": listed,
        }))
        .into_response())
    })
    .await
}

/// `202` means that the spend is held for a later block. It is not settled, and a
/// restart forgets it.
async fn spend<H: Gd08WorkHost>(
    State(wallets): State<Arc<Wallets<H>>>,
    headers: HeaderMap,
    wire: Bytes,
) -> Response {
    // Not a type that a web page may send without asking first.
    if headers
        .get(header::CONTENT_TYPE)
        .map(|value| value.as_bytes())
        != Some(SPEND_TYPE.as_bytes())
    {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    blocking(move || {
        let mut window = wallets
            .window
            .lock()
            .map_err(|_| Gd08WorkError::Unavailable("poisoned spend window".into()))?;
        if window.0.elapsed() >= WINDOW {
            *window = (
                Instant::now(),
                AttemptedAuthorizationBudgetV3::new(CHECKS_PER_WINDOW),
            );
        }
        let answer = |status: StatusCode, field: &str, text: String| {
            Ok((status, Json(serde_json::json!({ field: text }))).into_response())
        };
        match wallets.rpc.admit(&wire, &mut window.1) {
            Ok(admission) => {
                let txid = match admission {
                    Admission::Admitted { txid, .. } => {
                        wallets.host.admitted();
                        txid
                    }
                    Admission::WitnessVariantRecorded { txid, .. } => txid,
                };
                answer(StatusCode::ACCEPTED, "txid", txid)
            }
            Err(Gd08AdmissionError::Unavailable(error)) => Err(error),
            Err(Gd08AdmissionError::Refused(refusal)) => {
                let status = match &refusal {
                    Refusal::Decode(_) | Refusal::Invalid(_) => StatusCode::UNPROCESSABLE_ENTITY,
                    Refusal::DuplicateWitness
                    | Refusal::WitnessVariantLimit
                    | Refusal::Conflict { .. } => StatusCode::CONFLICT,
                    Refusal::AuthorizationBudget { .. } => StatusCode::TOO_MANY_REQUESTS,
                    Refusal::Capacity | Refusal::StaleEpoch { .. } | Refusal::InvalidLimits => {
                        StatusCode::SERVICE_UNAVAILABLE
                    }
                };
                answer(status, "error", format!("{refusal:?}"))
            }
        }
    })
    .await
}

async fn work<H: Gd08WorkHost>(State(service): State<Arc<Service<H>>>) -> Response {
    blocking(move || {
        let host = &service.host;
        host.ready().map_err(Gd08WorkError::Unavailable)?;
        service
            .rpc
            .work(host.now_ns(), |height| host.claim(height))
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

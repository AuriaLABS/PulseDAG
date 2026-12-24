//! A one-generation, loopback-only RPC fixture. No application routes.
use std::{fs, path::Path, sync::Arc, time::Duration};

use axum::{
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use pulsedag_rpc::pulsehash_d8_study::PulseHashD8NonceSubmission as Solution;
use serde_json::json;
use tokio::{net::TcpListener, sync::Notify, time::timeout};

use super::{audit, fixture, scan, FixtureIdentity, Stop, Writer};

struct Study {
    writer: Writer,
    finished: Arc<Notify>,
}

impl Study {
    fn open(&self) -> bool {
        self.writer.published.lock().unwrap().as_ref() == Some(&self.writer.base)
    }

    fn submit(&self, input: Solution) -> (StatusCode, String) {
        let writer = &self.writer;
        if !self.open() || input.job_id != writer.job.id() {
            return (StatusCode::CONFLICT, String::new());
        }
        let Some(header) = writer.resolve_nonce(&writer.job, &input).unwrap()
        else {
            return (StatusCode::UNPROCESSABLE_ENTITY, String::new());
        };
        // The study permits exactly the two independently replayable bodies.
        // Match only after verifying the proof on the retained template.
        let Some(index) = writer
            .fixture
            .successors
            .iter()
            .position(|block| block.header == header)
        else {
            return (StatusCode::UNPROCESSABLE_ENTITY, String::new());
        };
        // This rechecks the published base, database and job under one lock.
        if !writer.commit(index + 1, Stop::Never) {
            return (StatusCode::CONFLICT, String::new());
        }
        let id = writer.fixture.successors[index].hash.clone();
        (StatusCode::CREATED, id)
    }
}

async fn get_work(State(node): State<Arc<Study>>) -> Response {
    if !node.open() {
        node.finished.notify_one();
        return StatusCode::GONE.into_response();
    }
    let writer = &node.writer;
    Json(json!({
        "chain_id": writer.fixture.chain,
        "job_id": writer.job.id(),
        "header": writer.job.template(),
    }))
    .into_response()
}

async fn submit(
    State(node): State<Arc<Study>>,
    Json(input): Json<Solution>,
) -> (StatusCode, String) {
    tokio::task::spawn_blocking(move || node.submit(input))
        .await
        .unwrap()
}

pub(super) async fn serve(routes: Router, finished: Arc<Notify>) {
    let token = std::env::var("PULSEDAG_D8_TEST_TOKEN").unwrap();
    assert!(token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()));
    let app = Router::new()
        .nest(&format!("/{token}"), routes)
        .layer(DefaultBodyLimit::max(512));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    fs::write("port.tmp", port.to_string()).unwrap();
    fs::rename("port.tmp", "port").unwrap();
    let serve = async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move { finished.notified().await })
            .await
            .unwrap();
    };
    timeout(Duration::from_secs(60), serve).await.unwrap();
}

#[tokio::test]
#[ignore = "paired with the CPU miner by scripts/test_pulsehash_d8_loopback.py"]
async fn serve_and_recover() {
    let fixture = fixture();
    let path = Path::new("db");
    let writer = Writer::seed(&fixture, path);
    let mut variant = writer.job.template().clone();
    variant.timestamp_ns += 1;
    let reference_ns = variant.timestamp_ns;
    let other = writer
        .history
        .prepare_authenticated_snapshot_job(
            &writer.identity.authenticated(),
            variant,
            reference_ns,
        )
        .unwrap();
    assert_ne!(other.id(), writer.job.id());
    let solution = Solution {
        job_id: writer.job.id().into(),
        nonce: fixture.successors[0].header.nonce,
    };
    assert!(writer.resolve_nonce(&other, &solution).unwrap().is_none());

    let mut unsealed = writer.job.template().clone();
    unsealed.state_root = "00".repeat(32);
    let reference_ns = unsealed.timestamp_ns;
    assert!(writer
        .history
        .prepare_authenticated_snapshot_job(
            &writer.identity.authenticated(),
            unsealed,
            reference_ns,
        )
        .is_err());

    // Even a legitimately signed D=8 identity for a different chain cannot
    // authorize work from this locally pinned history.
    let mut foreign = fixture.clone();
    foreign.chain = "ac".repeat(32);
    let genesis = pulsedag_core::genesis_v3::dormant_native_genesis_envelope_v3_ns(
        &foreign.chain,
        fixture.genesis.timestamp_ns,
    )
    .unwrap();
    foreign.root = genesis.hash;
    foreign.genesis = genesis.header;
    let foreign_identity = FixtureIdentity::new(&foreign);
    let now_ns = writer.job.template().timestamp_ns;
    assert!(writer
        .history
        .resolve_authenticated_snapshot_nonce(
            &foreign_identity.authenticated(),
            &writer.job,
            &solution,
            now_ns,
        )
        .is_err());

    let profile = pulsedag_core::pow_v3::pulsehash_cpu_study::CpuProfile::new(&fixture.chain)
        .unwrap();
    let template = writer.job.template();
    let proof = profile.prepare(template, template.difficulty).unwrap();
    let bad_nonce = (0..512).find(|nonce| !proof.meets_target(*nonce)).unwrap();
    let invalid = Solution {
        job_id: writer.job.id().into(),
        nonce: bad_nonce,
    };
    assert!(writer.resolve_nonce(&writer.job, &invalid).unwrap().is_none());
    assert!(writer
        .history
        .resolve_authenticated_snapshot_nonce(
            &writer.identity.authenticated(),
            &writer.job,
            &solution,
            template.timestamp_ns - 1_000_000_001,
        )
        .unwrap()
        .is_none());

    let finished = Arc::new(Notify::new());
    let node = Arc::new(Study {
        writer,
        finished: finished.clone(),
    });
    let routes = Router::new()
        .route("/work", get(get_work).post(submit))
        .with_state(node.clone());
    serve(routes, finished).await;

    let writer = Arc::try_unwrap(node).ok().unwrap().writer;
    let rows = scan(&writer.db);
    assert_eq!(writer.published.lock().unwrap().as_ref(), Some(&rows));
    let winner = match (1..=2).find(|&i| fixture.extend(&writer.base, i) == rows) {
        Some(i) => i,
        None => panic!("missing or mixed durable generation"),
    };
    let old = writer.job;
    drop(writer.db);
    let blocks = audit(&fixture, path, winner);
    let current = fixture.pinned(path, winner);
    assert!(current
        .resolve_authenticated_snapshot_nonce(
            &writer.identity.authenticated(),
            &old,
            &solution,
            old.template().timestamp_ns,
        )
        .unwrap()
        .is_none());
    let tip = &blocks.last().unwrap().hash;
    println!("D8_RECOVERED {tip}");
}

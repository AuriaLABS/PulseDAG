//! One job per test process. A second process must recover the first release
//! before it can offer the pinned signed spend. No production route.
use std::sync::{Arc, OnceLock};

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use pulsedag_core::native_gd08_hybrid_ordinary_trial_v3::pulsehash::start_first_maturity_study;
use pulsedag_rpc::pulsehash_d8_study::PulseHashD8NonceSubmission as Solution;
use pulsedag_storage::{PulseHashMaturityJob, PulseHashMaturityJournal};
use tokio::sync::Notify;

use super::{
    bytes32, dormant_native_genesis_envelope_v3_ns, fs, json, loopback, BTreeMap, BlockEnvelopeV3,
    ChainBindingV3, DormantGd08OrdinaryHypothesisV3, Path, Value,
};

struct Work {
    journal: PulseHashMaturityJournal<'static>,
    job: PulseHashMaturityJob,
    finished: Arc<Notify>,
}

impl Work {
    fn submit(&self, input: Solution) -> (StatusCode, String) {
        match self
            .journal
            .submit_nonce(&self.job, &input.job_id, input.nonce)
        {
            Ok(edge) => (StatusCode::CREATED, edge.tip),
            Err(error) if error == "stale maturity proposal" => {
                (StatusCode::CONFLICT, String::new())
            }
            Err(error) if error == "invalid maturity solution" => {
                (StatusCode::UNPROCESSABLE_ENTITY, String::new())
            }
            Err(error) => panic!("unexpected maturity journal error: {error}"),
        }
    }
}

async fn get_work(State(work): State<Arc<Work>>) -> Response {
    if &work.journal.boundary().unwrap() != work.job.base() {
        work.finished.notify_one();
        return StatusCode::GONE.into_response();
    }
    Json(json!({
        "chain_id": work.job.draft().chain_id,
        "job_id": work.job.id(),
        "header": work.job.draft().header,
    }))
    .into_response()
}

async fn submit(
    State(work): State<Arc<Work>>,
    Json(input): Json<Solution>,
) -> (StatusCode, String) {
    tokio::task::spawn_blocking(move || work.submit(input))
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "paired with a fresh CPU worker for each position by the loopback runner"]
async fn serve_and_recover() {
    let index: usize = std::env::var("PULSEDAG_D8_STEP").unwrap().parse().unwrap();
    assert!(index < 2);
    let bytes = fs::read("exchange.json").unwrap();
    let blocks: Vec<BlockEnvelopeV3> = serde_json::from_slice(&bytes).unwrap();
    let (fixture, join, count) = match std::env::var("PULSEDAG_D8_PROFILE").unwrap().as_str() {
        "k3" => (
            include_str!("../../../../docs/fixtures/pulsehash_v1_1_maturity_d8.json"),
            5,
            7203,
        ),
        "k32" => (
            include_str!("../../../../docs/fixtures/pulsehash_v1_1_k32_settlement.json"),
            40,
            7207,
        ),
        _ => panic!("unknown maturity fixture"),
    };
    assert_eq!(blocks.len(), count);
    let (prefix, suffix) = blocks.split_at(count - 2);
    let pins: Value = serde_json::from_str(fixture).unwrap();
    let chain = pins["chain"].as_str().unwrap();
    let ns = pins["start"].as_u64().unwrap();
    let genesis = dormant_native_genesis_envelope_v3_ns(chain, ns).unwrap();
    assert_eq!(pins["genesis"], genesis.hash);
    // Each test process has a single immutable identity for its Axum state.
    static BINDING: OnceLock<ChainBindingV3> = OnceLock::new();
    let hash = bytes32(&genesis.hash);
    let binding = BINDING.get_or_init(|| ChainBindingV3::new(chain, hash).unwrap());
    let mut fork = BTreeMap::from([(genesis.hash.clone(), genesis)]);
    for block in &prefix[..=join] {
        assert!(fork.insert(block.hash.clone(), block.clone()).is_none());
    }
    let edges = &pins.get("eligible_only").unwrap_or(&pins)["edges"];
    let replay = || {
        let mut view = start_first_maturity_study(
            binding,
            ns,
            &prefix[join].hash,
            &fork,
            DormantGd08OrdinaryHypothesisV3::EligibleOnly,
        )
        .unwrap();
        for block in &prefix[join + 1..] {
            view.append(block).unwrap();
        }
        assert_eq!(edges[0]["tip"], view.boundary().tip);
        view
    };
    let path = Path::new("maturity-db");
    let journal = if index == 0 {
        PulseHashMaturityJournal::create(path, replay()).unwrap()
    } else {
        PulseHashMaturityJournal::recover(path, replay(), &suffix[..index]).unwrap()
    };
    let base = journal.boundary().unwrap();
    assert_eq!(edges[index]["tip"], base.tip);
    let mut template = suffix[index].clone();
    template.hash.clear();
    template.header.nonce = 0;
    let job = journal.prepare_job(&template).unwrap();
    println!("D8_BASE {}", json!(journal.commitments().unwrap()));
    let finished = Arc::new(Notify::new());
    let work = Arc::new(Work {
        journal,
        job,
        finished: finished.clone(),
    });
    let routes = Router::new()
        .route("/work", get(get_work).post(submit))
        .with_state(work.clone());
    loopback::serve(routes, finished).await;
    // Independently replay through the proposed block after the journal accepts work.
    let mut check = replay();
    for block in &suffix[..=index] {
        check.append(block).unwrap();
    }
    let expected = check.boundary().clone();
    assert_eq!(edges[index + 1]["tip"], expected.tip);
    assert_eq!(edges[index + 1]["root"], expected.root);
    assert_eq!(edges[index + 1]["fees"], expected.fees);
    assert_eq!(edges[index + 1]["balance"], expected.balance);
    assert_eq!(edges[index + 1]["reserved"], expected.reserved);
    assert_eq!(edges[index + 1]["issued"], expected.issued);
    assert_eq!(work.journal.boundary().unwrap(), expected);
    drop(work);
    let restored = PulseHashMaturityJournal::recover(path, replay(), &suffix[..=index]).unwrap();
    assert_eq!(restored.boundary().unwrap(), expected);
    println!("D8_DURABLE {}", json!(restored.commitments().unwrap()));
    println!("D8_RECOVERED {}", expected.tip);
}

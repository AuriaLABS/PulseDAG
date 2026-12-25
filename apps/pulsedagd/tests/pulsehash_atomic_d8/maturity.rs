//! Isolated loopback over one recovered position or two successive jobs.
//! The continuous case has no solved suffix in its server input.
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex, OnceLock,
};

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use pulsedag_core::{
    native_gd08_hybrid_ordinary_trial_v3::pulsehash::start_first_maturity_study, Transaction,
};
use pulsedag_rpc::pulsehash_d8_study::{
    PulseHashD8NonceSubmission as Solution, PulseHashMaturityRpc,
};
use pulsedag_storage::{PulseHashMaturityJournal, PulseHashNonceError};
use serde::Deserialize;
use tokio::sync::Notify;

use super::{
    bytes32, dormant_native_genesis_envelope_v3_ns, fs, json, loopback, BTreeMap, BlockEnvelopeV3,
    ChainBindingV3, DormantGd08OrdinaryHypothesisV3, FixtureIdentity, Path, Value,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    timestamp_ns: u64,
    transactions: Vec<Transaction>,
}

struct Work {
    rpc: PulseHashMaturityRpc<'static>,
    proposals: BTreeMap<u64, Proposal>,
    issued: AtomicUsize,
    accepted: Mutex<Vec<BlockEnvelopeV3>>,
    finished: Arc<Notify>,
}

impl Work {
    fn submit(&self, input: Solution) -> (StatusCode, String) {
        match self.rpc.submit(input) {
            Ok(block) => {
                let id = block.hash.clone();
                self.accepted.lock().unwrap().push(block);
                (StatusCode::CREATED, id)
            }
            Err(PulseHashNonceError::Stale) => (StatusCode::CONFLICT, String::new()),
            Err(PulseHashNonceError::Invalid) => (StatusCode::UNPROCESSABLE_ENTITY, String::new()),
            Err(PulseHashNonceError::Unavailable(_)) => {
                (StatusCode::SERVICE_UNAVAILABLE, String::new())
            }
        }
    }
}

async fn get_work(State(work): State<Arc<Work>>) -> Response {
    tokio::task::spawn_blocking(move || {
        let job = work.rpc.work(|score| {
            let input = work.proposals.get(&score)?;
            work.issued.fetch_add(1, Ordering::SeqCst);
            Some((input.timestamp_ns, input.transactions.clone()))
        });
        match job {
            Ok(Some(job)) => Json(job).into_response(),
            Ok(None) => {
                work.finished.notify_one();
                StatusCode::GONE.into_response()
            }
            Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        }
    })
    .await
    .unwrap()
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
#[ignore = "paired with a CPU worker by the loopback runner"]
async fn serve_and_recover() {
    let step = std::env::var("PULSEDAG_D8_STEP").unwrap();
    let continuous = step == "stream";
    let index = match step.as_str() {
        "0" | "stream" => 0,
        "1" => 1,
        _ => panic!("unknown maturity step"),
    };
    let bytes = fs::read("exchange.json").unwrap();
    let blocks: Vec<BlockEnvelopeV3> = serde_json::from_slice(&bytes).unwrap();
    let profile = std::env::var("PULSEDAG_D8_PROFILE").unwrap();
    let (fixture, join, count) = match profile.as_str() {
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
    assert_eq!(blocks.len(), if continuous { count - 2 } else { count });
    let (prefix, suffix) = blocks.split_at(count - 2);
    let pins: Value = serde_json::from_str(fixture).unwrap();
    let chain = pins["chain"].as_str().unwrap();
    let ns = pins["start"].as_u64().unwrap();
    let genesis = dormant_native_genesis_envelope_v3_ns(chain, ns).unwrap();
    assert_eq!(pins["genesis"], genesis.hash);
    static BINDING: OnceLock<ChainBindingV3> = OnceLock::new();
    let hash = bytes32(&genesis.hash);
    let binding = BINDING.get_or_init(|| ChainBindingV3::new(chain, hash).unwrap());
    // K=3 shares the independently pinned matrix/Q64/D=8 config with the
    // atomic corpus. K=32 commits its distinct eligible-prefix config.
    let config = match profile.as_str() {
        "k3" => bytes32("2642c0358484762aff0b82d5f45e80cfa819490d8cd0e8b7ed49be1ecf254b90"),
        "k32" => bytes32(pins["config"].as_str().unwrap()),
        _ => unreachable!("profile checked above"),
    };
    static IDENTITY: OnceLock<FixtureIdentity> = OnceLock::new();
    let identity =
        IDENTITY.get_or_init(|| FixtureIdentity::from_binding((*binding).clone(), config, ns));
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
        assert_eq!(view.boundary().score, 7200);
        if !continuous {
            assert_eq!(edges[0]["tip"], view.boundary().tip);
        }
        view
    };
    let path = Path::new("maturity-db");
    let journal = if index == 0 {
        PulseHashMaturityJournal::create(path, replay()).unwrap()
    } else {
        PulseHashMaturityJournal::recover(path, replay(), &suffix[..index]).unwrap()
    };
    let proposals = if continuous {
        let [first, second]: [Proposal; 2] =
            serde_json::from_slice(&fs::read("proposals.json").unwrap()).unwrap();
        BTreeMap::from([(7200, first), (7201, second)])
    } else {
        let base = journal.boundary().unwrap();
        assert_eq!(edges[index]["tip"], base.tip);
        let b = &suffix[index];
        BTreeMap::from([(
            base.score,
            Proposal {
                timestamp_ns: b.header.timestamp_ns,
                transactions: b.transactions.clone(),
            },
        )])
    };
    // Even a valid local signature for another D8 chain must not authorize
    // reading this work or committing a nonce to the replay journal.
    let foreign_chain = "ab".repeat(32);
    let foreign_genesis = dormant_native_genesis_envelope_v3_ns(&foreign_chain, ns).unwrap();
    let foreign = FixtureIdentity::from_binding(
        ChainBindingV3::new(foreign_chain, bytes32(&foreign_genesis.hash)).unwrap(),
        config,
        ns,
    );
    let wrong = foreign.authenticated();
    let reset_ns = ns + 1;
    let reset_genesis = dormant_native_genesis_envelope_v3_ns(chain, reset_ns).unwrap();
    let reset = FixtureIdentity::from_binding(
        ChainBindingV3::new(chain, bytes32(&reset_genesis.hash)).unwrap(),
        config,
        reset_ns,
    );
    let current = journal.accepted_base().unwrap();
    let proposal = &proposals[&current.boundary().score];
    assert_eq!(
        journal
            .authenticated_accepted_base(&identity.authenticated())
            .unwrap(),
        current
    );
    assert!(journal.authenticated_accepted_base(&wrong).is_err());
    assert!(journal
        .authenticated_accepted_base(&reset.authenticated())
        .is_err());
    assert!(journal
        .build_authenticated_job(&wrong, proposal.timestamp_ns, proposal.transactions.clone())
        .is_err());
    let job = journal
        .build_authenticated_job(
            &identity.authenticated(),
            proposal.timestamp_ns,
            proposal.transactions.clone(),
        )
        .unwrap();
    assert_eq!(
        journal.submit_authenticated_nonce(&wrong, &job, job.id(), 0),
        Err(PulseHashNonceError::Unavailable(
            "maturity startup identity differs from audited replay".to_owned()
        ))
    );
    assert_eq!(journal.accepted_base().unwrap(), current);
    println!("D8_BASE {}", json!(journal.commitments().unwrap()));
    let finished = Arc::new(Notify::new());
    let work = Arc::new(Work {
        rpc: PulseHashMaturityRpc::new(journal, identity.authenticated()).unwrap(),
        proposals,
        issued: AtomicUsize::new(0),
        accepted: Mutex::new(Vec::new()),
        finished: finished.clone(),
    });
    let routes = Router::new()
        .route("/work", get(get_work).post(submit))
        .with_state(work.clone());
    loopback::serve(routes, finished).await;
    let work = Arc::try_unwrap(work).ok().unwrap();
    let mut accepted = work.accepted.into_inner().unwrap();
    assert_eq!(work.issued.into_inner(), work.proposals.len());
    assert_eq!(accepted.len(), work.proposals.len());
    accepted.sort_by_key(|b| b.header.height);
    let mut history = suffix[..index].to_vec();
    history.extend(accepted);
    if !continuous {
        assert_eq!(json!(history), json!(suffix[..=index]));
    }

    // Rebuild solely from the opening and actual receipts. Check each
    // economic boundary independently, including the fee on the signed job.
    let mut check = replay();
    for (i, block) in history.iter().enumerate() {
        check.append(block).unwrap();
        let edge = check.boundary();
        assert_eq!(edges[i + 1]["root"], edge.root);
        assert_eq!(edges[i + 1]["fees"], edge.fees);
        assert_eq!(edges[i + 1]["balance"], edge.balance);
        assert_eq!(edges[i + 1]["reserved"], edge.reserved);
        assert_eq!(edges[i + 1]["issued"], edge.issued);
        if continuous {
            println!("D8_POSITION {} {}", edge.score, edge.tip);
        }
    }
    let expected = check.boundary().clone();
    let journal = work.rpc.into_journal();
    assert_eq!(journal.boundary().unwrap(), expected);
    drop(journal);
    let restored = PulseHashMaturityJournal::recover(path, replay(), &history).unwrap();
    assert_eq!(restored.boundary().unwrap(), expected);
    println!("D8_DURABLE {}", json!(restored.commitments().unwrap()));
    println!("D8_RECOVERED {}", expected.tip);
}

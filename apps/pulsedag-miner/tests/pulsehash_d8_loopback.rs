#![cfg(feature = "pulsehash-study")]
//! Isolated CPU worker paired with the disposable daemon test process.
use std::time::Duration;

use pulsedag_core::{
    header_v3::{compute_block_hash_v3, BlockHeaderV3},
    pow_v3::pulsehash_cpu_study::CpuProfile,
    ChainBindingV3,
};
use pulsedag_miner::protocol_backend::{mine_pulsehash_study_job, ProtocolNoncePartition};
use reqwest::{redirect::Policy, Client, Response, StatusCode};
use serde::Deserialize;
use serde_json::{json, Value};

#[path = "pulsehash_d8_loopback/local.rs"]
mod local;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Work {
    chain_id: String,
    job_id: String,
    header: BlockHeaderV3,
}

async fn send(client: &Client, url: &str, body: &Value) -> Response {
    client.post(url).json(body).send().await.unwrap()
}

fn connection() -> (Client, String) {
    let token = std::env::var("PULSEDAG_D8_TEST_TOKEN").unwrap();
    assert!(token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()));
    let port: u16 = std::env::var("PULSEDAG_D8_TEST_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let url = format!("http://127.0.0.1:{port}/{token}/work");
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .pool_max_idle_per_host(0)
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap();
    (client, url)
}

#[tokio::test]
#[ignore = "paired with a disposable daemon by scripts/test_pulsehash_d8_loopback.py"]
async fn mine_and_submit() {
    let (client, url) = connection();
    let response = client.get(&url).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let work: Work = response.json().await.unwrap();
    let pins: Value = serde_json::from_str(include_str!(
        "../../../docs/fixtures/pulsehash_v1_1_atomic_d8.json"
    ))
    .unwrap();
    assert_eq!(pins["chain"], work.chain_id);
    let mut expected = pins["successors"][0]["header"].clone();
    expected["nonce"] = json!(0);
    assert_eq!(expected, json!(work.header));
    assert_eq!(work.job_id, std::env::var("PULSEDAG_D8_TEST_JOB").unwrap());
    let profile = CpuProfile::new(pins["chain"].as_str().unwrap()).unwrap();
    let job = profile.prepare(&work.header, 0x207f_ffff).unwrap();
    let mut submissions = Vec::new();
    let mut ids = Vec::new();
    for (index, lane) in [0, 1].into_iter().enumerate() {
        let partition = ProtocolNoncePartition::new(lane, 3, 16).unwrap();
        let nonce = mine_pulsehash_study_job(&job, partition).unwrap().unwrap();
        let mut solved = work.header.clone();
        solved.nonce = nonce;
        let id = compute_block_hash_v3(&solved, &work.chain_id).unwrap();
        assert_eq!(pins["successors"][index]["hash"], id);
        ids.push(id);
        submissions.push(json!({"job_id": work.job_id, "nonce": nonce}));
    }
    assert_ne!(ids[0], ids[1]);
    let mut wrong = submissions[0].clone();
    wrong["job_id"] = json!("00".repeat(32));
    let stale = send(&client, &url, &wrong).await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let mut injected = submissions[0].clone();
    injected["header"] = expected;
    let extra = send(&client, &url, &injected).await;
    assert_eq!(extra.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let wrong_nonce = (0..512).find(|nonce| !job.meets_target(*nonce)).unwrap();
    let invalid = json!({"job_id": work.job_id, "nonce": wrong_nonce});
    let bad = send(&client, &url, &invalid).await;
    assert_eq!(bad.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let (a, b) = tokio::join!(
        send(&client, &url, &submissions[0]),
        send(&client, &url, &submissions[1])
    );
    let (winner, index) = match (a.status(), b.status()) {
        (StatusCode::CREATED, StatusCode::CONFLICT) => (a, 0),
        (StatusCode::CONFLICT, StatusCode::CREATED) => (b, 1),
        pair => panic!("expected exactly one durable acknowledgement, got {pair:?}"),
    };
    let receipt = winner.text().await.unwrap();
    assert_eq!(receipt, ids[index]);
    for solution in &submissions {
        let retry = send(&client, &url, solution).await;
        assert_eq!(retry.status(), StatusCode::CONFLICT);
    }
    let retired = client.get(&url).send().await.unwrap();
    assert_eq!(retired.status(), StatusCode::GONE);
    println!("D8_ACK {receipt}");
}

#[tokio::test]
#[ignore = "paired with the maturity journal by scripts/test_pulsehash_d8_loopback.py"]
async fn mine_maturity() {
    let (client, url) = connection();
    let index: usize = std::env::var("PULSEDAG_D8_STEP").unwrap().parse().unwrap();
    assert!(index < 2);
    let response = client.get(&url).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let work: Work = response.json().await.unwrap();
    // Work that succeeds under KHeavyHash only. The core test cross-checks the K=32 pair.
    let (fixture, rejected_nonce) = match std::env::var("PULSEDAG_D8_PROFILE").unwrap().as_str() {
        "k3" => (
            include_str!("../../../docs/fixtures/pulsehash_v1_1_maturity_d8.json"),
            [2, 7][index],
        ),
        "k32" => (
            include_str!("../../../docs/fixtures/pulsehash_v1_1_k32_settlement.json"),
            [1, 6][index],
        ),
        _ => panic!("unknown maturity fixture"),
    };
    let pins: Value = serde_json::from_str(fixture).unwrap();
    let edges = &pins.get("eligible_only").unwrap_or(&pins)["edges"];
    let next = &edges[index + 1];
    assert_eq!(pins["chain"], work.chain_id);
    assert_eq!(work.header.nonce, 0);
    assert_eq!(work.header.parents.len(), 1);
    assert_eq!(edges[index]["tip"], work.header.parents[0]);
    assert_eq!(next["root"], work.header.state_root);
    assert_eq!(next["height"], work.header.height);
    assert_eq!(work.job_id, std::env::var("PULSEDAG_D8_TEST_JOB").unwrap());

    if index == 1 {
        let old = std::env::var("PULSEDAG_D8_PREVIOUS").unwrap();
        let stale = send(&client, &url, &serde_json::from_str(&old).unwrap()).await;
        assert_eq!(stale.status(), StatusCode::CONFLICT);
    }
    let expected: BlockHeaderV3 =
        serde_json::from_str(&std::env::var("PULSEDAG_D8_TEST_HEADER").unwrap()).unwrap();
    assert_eq!(work.header, expected);
    let profile = CpuProfile::new(pins["chain"].as_str().unwrap()).unwrap();
    let job = profile.prepare(&work.header, 0x207f_ffff).unwrap();
    assert!(!job.meets_target(rejected_nonce));
    let bad = json!({"job_id": work.job_id, "nonce": rejected_nonce});
    let rejected = send(&client, &url, &bad).await;
    assert_eq!(rejected.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let partition = ProtocolNoncePartition::new(0, 1, 4096).unwrap();
    let nonce = mine_pulsehash_study_job(&job, partition).unwrap().unwrap();
    let mut solved = work.header;
    solved.nonce = nonce;
    let id = compute_block_hash_v3(&solved, &work.chain_id).unwrap();
    assert_eq!(next["tip"], id);
    let solution = json!({"job_id": work.job_id, "nonce": nonce});
    let mut injection = solution.clone();
    injection["transactions"] = json!([]);
    let extra = send(&client, &url, &injection).await;
    assert_eq!(extra.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let (a, b) = tokio::join!(
        send(&client, &url, &solution),
        send(&client, &url, &solution)
    );
    let winner = match (a.status(), b.status()) {
        (StatusCode::CREATED, StatusCode::CONFLICT) => a,
        (StatusCode::CONFLICT, StatusCode::CREATED) => b,
        pair => panic!("expected exactly one maturity receipt, got {pair:?}"),
    };
    assert_eq!(winner.text().await.unwrap(), id);
    let retry = send(&client, &url, &solution).await;
    assert_eq!(retry.status(), StatusCode::CONFLICT);
    let retired = client.get(&url).send().await.unwrap();
    assert_eq!(retired.status(), StatusCode::GONE);
    println!("D8_SOLUTION {solution}");
    println!("D8_ACK {id}");
}

/// A single worker pulls two generations without restarting. Neither an
/// expected job ID nor a winning nonce is passed to the process.
#[tokio::test]
#[ignore = "paired with a continuous maturity issuer by the loopback runner"]
async fn mine_stream() {
    let (client, url) = connection();
    let (lane, join, fixture) = match std::env::var("PULSEDAG_D8_PROFILE").unwrap().as_str() {
        "k3" => (
            1,
            5,
            include_str!("../../../docs/fixtures/pulsehash_v1_1_maturity_d8.json"),
        ),
        "k32" => (
            1,
            40,
            include_str!("../../../docs/fixtures/pulsehash_v1_1_k32_settlement.json"),
        ),
        _ => panic!("unknown profile"),
    };
    let pins: Value = serde_json::from_str(fixture).unwrap();
    let genesis = hex::decode(pins["genesis"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    let binding = ChainBindingV3::new(pins["chain"].as_str().unwrap(), genesis).unwrap();
    let (mut view, proposals) = local::replay(&binding, &pins, join);
    let mut previous: Option<(Value, String)> = None;
    for (index, input) in proposals.into_iter().enumerate() {
        let mut block = view
            .build_draft(input.timestamp_ns, input.transactions)
            .unwrap();
        let get = || async {
            let r = client.get(&url).send().await.unwrap();
            assert_eq!(r.status(), StatusCode::OK);
            r.json::<Work>().await.unwrap()
        };
        let (work, again) = tokio::join!(get(), get());
        assert_eq!(work.job_id, again.job_id);
        assert_eq!(work.header, again.header);
        assert_eq!(work.chain_id, again.chain_id);
        assert_eq!(work.header.nonce, 0);
        let job = local::check(&view, index as u64 + 1, &block, &work);
        if let Some((old, tip)) = &previous {
            assert_ne!(old["job_id"], work.job_id);
            assert_eq!(work.header.parents.as_slice(), std::slice::from_ref(tip));
            assert_eq!(
                send(&client, &url, old).await.status(),
                StatusCode::CONFLICT
            );
        }
        let bad = (0..4096).find(|n| !job.meets_target(*n)).unwrap();
        let invalid = json!({"job_id": work.job_id, "nonce":bad});
        assert_eq!(
            send(&client, &url, &invalid).await.status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(get().await.job_id, work.job_id);

        // Skip the first valid solution on the release. The second parent
        // must be this lane's actual winner, never the canonical fixture tip.
        let (start, stride) = if index == 0 { (lane, 2) } else { (0, 1) };
        let partition = ProtocolNoncePartition::new(start, stride, 4096).unwrap();
        let nonce = mine_pulsehash_study_job(&job, partition).unwrap().unwrap();
        block.header.nonce = nonce;
        let id = compute_block_hash_v3(&block.header, binding.chain_id()).unwrap();
        let solution = json!({"job_id": work.job_id, "nonce":nonce});
        let (left, right) = tokio::join!(
            send(&client, &url, &solution),
            send(&client, &url, &solution)
        );
        let winner = match (left.status(), right.status()) {
            (StatusCode::CREATED, StatusCode::CONFLICT) => left,
            (StatusCode::CONFLICT, StatusCode::CREATED) => right,
            pair => panic!("expected one receipt, got {pair:?}"),
        };
        assert_eq!(winner.text().await.unwrap(), id);
        block.hash.clone_from(&id);
        view.append(&block).unwrap();
        assert_eq!(view.boundary().tip, id);
        assert_eq!(
            send(&client, &url, &solution).await.status(),
            StatusCode::CONFLICT
        );
        println!(
            "D8_MINED {}",
            json!({"chain":binding.chain_id(),"solution":solution,"header":block.header,"tip":id})
        );
        previous = Some((solution, id));
    }
    assert_eq!(
        client.get(&url).send().await.unwrap().status(),
        StatusCode::GONE
    );
    println!("D8_ACK {}", previous.unwrap().1);
}

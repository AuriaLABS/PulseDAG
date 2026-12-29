#![cfg(feature = "pulsehash-study")]
//! Separate miner processes against one node over loopback HTTP.
//!
//! The restart test launches three copies of this test binary. The separate
//! executable test launches the compiled CPU miner with a signed local pin.

use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader, Write},
    net::SocketAddr,
    ops::ControlFlow,
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};

use axum::{http::StatusCode, routing::get, Json, Router};
use pulsedag_core::{
    block_envelope_v3::BlockEnvelopeV3, pow_v3::pulsehash_cpu_study::CpuProfile,
    types::Transaction, ChainBindingV3,
};
use pulsedag_miner::gd08_worker::{Gd08Worker, Gd08WorkerEvent};
use pulsedag_rpc::pulsehash_d8_study::{gd08_work_router, Gd08WorkHost, Gd08WorkRpc};
use pulsedag_storage::{Gd08BaseV3, Gd08JournalV3};
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};

#[path = "gd08_loopback/executable.rs"]
mod executable;
mod gd08_support;
use gd08_support::{authenticate, claim, fixture, START, STEP};

const NODE: &str = "PULSEDAG_GD08_TEST_NODE";
const LANE: &str = "PULSEDAG_GD08_TEST_LANE";
const WORKERS: u64 = 3;
/// Generous: it only bounds a hang.
const PATIENCE: Duration = Duration::from_secs(120);

struct Host {
    binding: &'static ChainBindingV3,
    clock: AtomicU64,
    published: Mutex<Vec<BlockEnvelopeV3>>,
}

impl Gd08WorkHost for Host {
    fn now_ns(&self) -> u64 {
        self.clock.fetch_add(STEP, Ordering::SeqCst)
    }

    fn claim(&self, height: u64) -> Result<Transaction, String> {
        claim(self.binding, 1)(height)
    }

    fn published(&self, block: &BlockEnvelopeV3) {
        self.published.lock().unwrap().push(block.clone());
    }
}

struct Node {
    rpc: Arc<Gd08WorkRpc<'static>>,
    address: SocketAddr,
    stop: oneshot::Sender<()>,
    server: JoinHandle<()>,
}

impl Node {
    async fn start(
        journal: Gd08JournalV3<'static>,
        profile: &'static CpuProfile,
        host: &Arc<Host>,
        address: &str,
    ) -> Self {
        let rpc = Arc::new(Gd08WorkRpc::new(journal, profile).unwrap());
        let listener = TcpListener::bind(address).await.unwrap();
        let address = listener.local_addr().unwrap();
        let routes = gd08_work_router(rpc.clone(), host.clone());
        let (stop, stopped) = oneshot::channel();
        let server = tokio::spawn(async move {
            axum::serve(listener, routes)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await
                .unwrap();
        });
        Self {
            rpc,
            address,
            stop,
            server,
        }
    }

    /// Finish open requests and release the journal.
    async fn stop(self) -> Gd08BaseV3 {
        self.stop.send(()).unwrap();
        self.server.await.unwrap();
        // The killed miner may have left a request running without a connection.
        let mut rpc = self.rpc;
        for _ in 0..1_000 {
            match Arc::try_unwrap(rpc) {
                Ok(rpc) => return rpc.into_journal().base().unwrap(),
                Err(shared) => rpc = shared,
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("a request never finished");
    }
}

struct Miner(Child);

impl Miner {
    /// Receipts arrive on `mined`, tagged with the lane.
    fn start(node: SocketAddr, lane: u64, mined: mpsc::Sender<(u64, String)>) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "worker_process", "--ignored", "--nocapture"])
            .env(NODE, node.to_string())
            .env(LANE, lane.to_string())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        std::thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                if let Some(hash) = line.strip_prefix("MINED ") {
                    let _ = mined.send((lane, hash.to_owned()));
                }
            }
        });
        Self(child)
    }

    fn running(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }
}

impl Drop for Miner {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The body of a miner process. It is given an address, a lane and the chain identity.
#[tokio::test]
#[ignore = "started as a separate process by the test below"]
async fn worker_process() {
    let read = |name| std::env::var(name).unwrap();
    let worker = Gd08Worker::new(
        read(NODE).parse().unwrap(),
        "/",
        fixture().profile,
        read(LANE).parse().unwrap(),
        WORKERS,
    )
    .unwrap();
    println!();
    worker
        .run(|event| {
            if let Gd08WorkerEvent::Mined(hash) = event {
                let mut out = std::io::stdout().lock();
                writeln!(out, "MINED {hash}").unwrap();
                out.flush().unwrap();
            }
            ControlFlow::Continue(())
        })
        .await
        .unwrap();
}

/// Wait until every listed lane has at least `count` more receipts.
fn collect(
    receipts: &mpsc::Receiver<(u64, String)>,
    lanes: &[u64],
    count: usize,
    all: &mut Vec<String>,
    previous: &BTreeSet<String>,
) {
    let deadline = Instant::now() + PATIENCE;
    let mut seen = vec![0; WORKERS as usize];
    while lanes.iter().any(|lane| seen[*lane as usize] < count) {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("one or more miners stalled");
        let (lane, hash) = receipts.recv_timeout(remaining).expect("miners stalled");
        if !previous.contains(&hash) {
            seen[lane as usize] += 1;
        }
        all.push(hash);
    }
}

fn open(
    path: &Path,
    startup: &'static pulsedag_core::pulsehash_startup_study::AuthenticatedD8Startup<'static>,
    fixture: &'static gd08_support::Fixture,
) -> Gd08JournalV3<'static> {
    Gd08JournalV3::open(path, startup, &fixture.profile, &fixture.genesis).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn miner_processes_survive_a_node_restart_and_a_killed_peer() {
    // The journal borrows its identity, and served state must be `'static`.
    let fixture: &'static _ = Box::leak(Box::new(fixture()));
    let startup: &'static _ = Box::leak(Box::new(authenticate(&fixture.pin)));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let host = Arc::new(Host {
        binding: startup.binding(),
        clock: AtomicU64::new(START + STEP),
        published: Mutex::new(Vec::new()),
    });
    let journal =
        Gd08JournalV3::create(&path, startup, &fixture.profile, &fixture.genesis).unwrap();
    let node = Node::start(journal, &fixture.profile, &host, "127.0.0.1:0").await;
    let address = node.address;

    let (sender, receipts) = mpsc::channel();
    let mut mined = Vec::new();
    let mut miners: Vec<_> = (0..WORKERS)
        .map(|lane| Miner::start(address, lane, sender.clone()))
        .collect();
    let mut wait = |lanes: &[u64], previous: &BTreeSet<String>| {
        tokio::task::block_in_place(|| collect(&receipts, lanes, 3, &mut mined, previous));
    };
    wait(&[0, 1, 2], &BTreeSet::new());

    // One miner dies without notice. The others do not depend on it.
    miners.pop();
    wait(&[0, 1], &BTreeSet::new());

    // The node restarts from disk on the same port. The miners reconnect by themselves.
    let before = node.stop().await;
    // Late stdout from the old session must not count as a successful reconnect.
    let previous = host
        .published
        .lock()
        .unwrap()
        .iter()
        .map(|block| block.hash.clone())
        .collect();
    let journal = open(&path, startup, fixture);
    assert_eq!(journal.base().unwrap(), before);
    let node = Node::start(journal, &fixture.profile, &host, &address.to_string()).await;
    wait(&[0, 1], &previous);
    assert!(miners.iter_mut().all(Miner::running));
    drop(miners);
    let last = node.stop().await;
    assert!(last.generation > before.generation);

    drop(sender);
    mined.extend(receipts.iter().map(|(_, hash)| hash));
    let published = host.published.lock().unwrap();
    let hashes: BTreeSet<_> = published.iter().map(|block| block.hash.clone()).collect();
    // One block per publication, and no receipt without its block.
    assert_eq!(hashes.len(), published.len());
    assert_eq!(last.generation, published.len() as u64);
    assert_eq!(mined.iter().collect::<BTreeSet<_>>().len(), mined.len());
    assert!(mined.iter().all(|hash| hashes.contains(hash)));

    // A second node reaches the same state from the relayed blocks alone.
    let peer = Gd08JournalV3::create(
        &dir.path().join("peer"),
        startup,
        &fixture.profile,
        &fixture.genesis,
    )
    .unwrap();
    let mut relayed: Vec<_> = published.iter().collect();
    relayed.sort_by_key(|block| block.header.height);
    for block in relayed {
        peer.accept(block).unwrap();
    }
    let replayed = peer.base().unwrap();
    assert_eq!((&replayed.tip, &replayed.totals), (&last.tip, &last.totals));
    assert_eq!(open(&path, startup, fixture).base().unwrap(), last);
}

/// Serve one real header with a scripted answer to each submission, in order.
async fn scripted(chain: String, answers: Vec<(StatusCode, &'static str)>) -> SocketAddr {
    let mut header = fixture().genesis.header;
    header.height = 1;
    header.parents = vec!["11".repeat(32)];
    header.difficulty = 0x207f_ffff;
    header.nonce = 0;
    let work = serde_json::json!({ "chain_id": chain, "job_id": "job", "header": header });
    let answers = Arc::new(Mutex::new(answers.into_iter()));
    let routes = Router::new().route(
        "/",
        get(move || async move { Json(work) })
            .post(move || async move { answers.lock().unwrap().next().unwrap() }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    address
}

#[tokio::test]
async fn workers_report_uncertain_blocks_and_stop_on_a_disagreement() {
    let chain = fixture().profile.chain_id().to_owned();
    let run = |address| async move {
        let mut events = Vec::new();
        let result = Gd08Worker::new(address, "/", fixture().profile, 0, 1)
            .unwrap()
            .run(|event| {
                let retry = matches!(event, Gd08WorkerEvent::Retrying(_));
                events.push(event);
                if retry {
                    ControlFlow::Continue(())
                } else {
                    ControlFlow::Break(())
                }
            })
            .await;
        (events, result.map_err(|error| error.to_string()))
    };

    let node = scripted(chain.clone(), vec![(StatusCode::CONFLICT, "")]).await;
    let (events, result) = run(node).await;
    assert_eq!(result, Ok(()));
    assert!(matches!(events[..], [Gd08WorkerEvent::Stale(_)]));

    // The first answer leaves open whether the block was written.
    let answers = vec![
        (StatusCode::SERVICE_UNAVAILABLE, "disk"),
        (StatusCode::CONFLICT, ""),
    ];
    let (events, result) = run(scripted(chain.clone(), answers).await).await;
    assert_eq!(result, Ok(()));
    assert!(matches!(
        events[..],
        [
            Gd08WorkerEvent::Retrying(_),
            Gd08WorkerEvent::Unconfirmed(_)
        ]
    ));

    let node = scripted(chain.clone(), vec![(StatusCode::CREATED, "another")]).await;
    let (events, result) = run(node).await;
    assert!(events.is_empty());
    assert!(result.unwrap_err().contains("another block"));

    let node = scripted(chain, vec![(StatusCode::UNPROCESSABLE_ENTITY, "")]).await;
    assert!(run(node).await.1.unwrap_err().contains("refused"));

    let node = scripted("ab".repeat(32), Vec::new()).await;
    assert!(run(node).await.1.unwrap_err().contains("another chain"));

    let remote = "192.0.2.1:80".parse().unwrap();
    assert!(Gd08Worker::new(remote, "/", fixture().profile, 0, 1).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn http_answers_match_the_work_service() {
    use axum::{
        body::{to_bytes, Body},
        http::Request,
    };
    use tower::ServiceExt;

    let fixture: &'static _ = Box::leak(Box::new(fixture()));
    let startup: &'static _ = Box::leak(Box::new(authenticate(&fixture.pin)));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let journal =
        Gd08JournalV3::create(&path, startup, &fixture.profile, &fixture.genesis).unwrap();
    let host = Arc::new(Host {
        binding: startup.binding(),
        clock: AtomicU64::new(START + STEP),
        published: Mutex::new(Vec::new()),
    });
    let rpc = Arc::new(Gd08WorkRpc::new(journal, &fixture.profile).unwrap());
    let routes = gd08_work_router(rpc.clone(), host.clone());
    let send = |method: &str, body: String| {
        let request = Request::builder()
            .method(method)
            .uri("/")
            .header("content-type", "application/json")
            .body(Body::from(body))
            .unwrap();
        let routes = routes.clone();
        async move {
            let response = routes.oneshot(request).await.unwrap();
            let status = response.status();
            let body = to_bytes(response.into_body(), 1 << 16).await.unwrap();
            (status, String::from_utf8(body.to_vec()).unwrap())
        }
    };

    let (status, body) = send("GET", String::new()).await;
    assert_eq!(status, StatusCode::OK);
    let work: serde_json::Value = serde_json::from_str(&body).unwrap();
    let header = serde_json::from_value(work["header"].clone()).unwrap();
    let job = fixture.profile.prepare(&header, header.difficulty).unwrap();
    let solution = |good: bool, job_id: &serde_json::Value| {
        let nonce = (0..4_096).find(|n| job.meets_target(*n) == good).unwrap();
        serde_json::json!({ "job_id": job_id, "nonce": nonce })
    };
    let good = solution(true, &work["job_id"]);
    // The worker may not add anything to its answer.
    let mut extra = good.clone();
    extra["header"] = work["header"].clone();
    let unknown = solution(true, &"00".into());
    for (body, expected) in [
        (extra.to_string(), StatusCode::UNPROCESSABLE_ENTITY),
        ("x".repeat(513), StatusCode::PAYLOAD_TOO_LARGE),
        (
            solution(false, &work["job_id"]).to_string(),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (unknown.to_string(), StatusCode::CONFLICT),
    ] {
        assert_eq!(send("POST", body).await.0, expected);
    }
    assert_eq!(rpc.journal().base().unwrap().generation, 0);

    let (status, receipt) = send("POST", good.to_string()).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(rpc.journal().base().unwrap().tip, receipt);
    assert_eq!(host.published.lock().unwrap()[0].hash, receipt);
    // A worker that lost the answer gets it again, and the block is relayed once.
    assert_eq!(
        send("POST", good.to_string()).await,
        (StatusCode::CREATED, receipt)
    );
    assert_eq!(host.published.lock().unwrap().len(), 1);
}

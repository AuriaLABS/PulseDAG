#![cfg(feature = "pulsehash-study")]
//! Mining over the durable GD-08 history with the real CPU worker.

use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Barrier,
};

use pulsedag_core::{
    block_envelope_v3::BlockEnvelopeV3, pow_v3::pulsehash_cpu_study::CpuProfile, types::Transaction,
};
use pulsedag_miner::protocol_backend::{mine_pulsehash_study_job, ProtocolNoncePartition};
use pulsedag_rpc::pulsehash_d8_study::{
    gd08_node_router, Gd08Work, Gd08WorkError, Gd08WorkHost, Gd08WorkRpc,
    PulseHashD8NonceSubmission as Solution,
};
use pulsedag_storage::Gd08JournalV3;

mod gd08_support;
use gd08_support::{authenticate, claim, fixture, Owner, START, STEP};

/// What a worker does: it only sees the header.
fn solve(profile: &CpuProfile, work: &Gd08Work, lane: u64) -> Solution {
    let job = profile
        .prepare(&work.header, work.header.difficulty)
        .unwrap();
    let partition = ProtocolNoncePartition::new(lane, 4, 4_096).unwrap();
    Solution {
        job_id: work.job_id.clone(),
        nonce: mine_pulsehash_study_job(&job, partition).unwrap().unwrap(),
    }
}

#[test]
fn late_solutions_become_siblings_that_the_next_block_merges() {
    let fixture = fixture();
    let startup = authenticate(&fixture.pin);
    let binding = startup.binding();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let journal =
        Gd08JournalV3::create(&path, &startup, &fixture.profile, &fixture.genesis).unwrap();
    let rpc = Gd08WorkRpc::new(journal, &fixture.profile).unwrap();

    let first = rpc.work(START + STEP, claim(binding, 1)).unwrap();
    // The same job until the state changes, whatever the clock or the body say.
    assert_eq!(
        rpc.work(START + 2 * STEP, claim(binding, 9)).unwrap(),
        first
    );
    assert_eq!(first.header.parents, vec![fixture.genesis.hash.clone()]);

    // A peer block arrives while the worker is still hashing `first`.
    let peer_dir = tempfile::tempdir().unwrap();
    let peer = Gd08WorkRpc::new(
        Gd08JournalV3::create(
            &peer_dir.path().join("journal"),
            &startup,
            &fixture.profile,
            &fixture.genesis,
        )
        .unwrap(),
        &fixture.profile,
    )
    .unwrap();
    let theirs = peer.work(START + STEP, claim(binding, 2)).unwrap();
    let theirs = peer
        .submit(&solve(&fixture.profile, &theirs, 0))
        .unwrap()
        .block;
    rpc.journal().accept(&theirs).unwrap();
    let second = rpc.work(START + 2 * STEP, claim(binding, 1)).unwrap();
    assert_eq!(second.header.parents, vec![theirs.hash.clone()]);

    // The late solution is still a block. Sending it again gives the same receipt.
    let late = solve(&fixture.profile, &first, 1);
    let ours = rpc.submit(&late).unwrap();
    assert!(!ours.repeated);
    let ours = ours.block;
    let again = rpc.submit(&late).unwrap();
    assert!(again.repeated && again.block.hash == ours.hash);
    assert_eq!(rpc.journal().base().unwrap().generation, 2);

    let merge = rpc.work(START + 2 * STEP, claim(binding, 1)).unwrap();
    let mut both = vec![ours.hash.clone(), theirs.hash.clone()];
    both.sort_unstable();
    assert_eq!(merge.header.parents, both);
    let merged = rpc
        .submit(&solve(&fixture.profile, &merge, 0))
        .unwrap()
        .block;
    let base = rpc.journal().base().unwrap();
    // Three blue blocks, three paid positions.
    assert_eq!((&base.tip, base.totals.score), (&merged.hash, 3));

    // The peer reaches the same state from the relayed blocks.
    peer.journal().accept(&ours).unwrap();
    peer.journal().accept(&merged).unwrap();
    assert_eq!(peer.journal().base().unwrap(), base);

    drop(rpc.into_journal());
    let reopened =
        Gd08JournalV3::open(&path, &startup, &fixture.profile, &fixture.genesis).unwrap();
    assert_eq!(reopened.base().unwrap(), base);
}

#[test]
fn two_solutions_of_one_job_are_two_paid_blocks() {
    let fixture = fixture();
    let startup = authenticate(&fixture.pin);
    let binding = startup.binding();
    let dir = tempfile::tempdir().unwrap();
    let journal = Gd08JournalV3::create(
        &dir.path().join("journal"),
        &startup,
        &fixture.profile,
        &fixture.genesis,
    )
    .unwrap();
    let rpc = Gd08WorkRpc::new(journal, &fixture.profile).unwrap();
    let work = rpc.work(START + STEP, claim(binding, 1)).unwrap();
    let [left, right] = [0, 1].map(|lane| {
        let solution = rpc.submit(&solve(&fixture.profile, &work, lane)).unwrap();
        assert!(!solution.repeated);
        solution.block
    });
    assert_ne!(left.hash, right.hash);
    assert_eq!(left.header.merkle_root, right.header.merkle_root);
    let one = rpc.journal().base().unwrap().totals;
    let merge = rpc.work(START + 2 * STEP, claim(binding, 1)).unwrap();
    rpc.submit(&solve(&fixture.profile, &merge, 0)).unwrap();
    let all = rpc.journal().base().unwrap().totals;
    assert_eq!((one.score, all.score), (1, 3));
    assert_eq!(all.reserved, 3 * one.reserved);
}

#[test]
fn bad_nonces_unknown_jobs_and_bad_bodies_change_nothing() {
    let fixture = fixture();
    let startup = authenticate(&fixture.pin);
    let binding = startup.binding();
    let dir = tempfile::tempdir().unwrap();
    let journal = Gd08JournalV3::create(
        &dir.path().join("journal"),
        &startup,
        &fixture.profile,
        &fixture.genesis,
    )
    .unwrap();
    let rpc = Gd08WorkRpc::new(journal, &fixture.profile).unwrap();
    let before = rpc.journal().base().unwrap();

    let foreign = pulsedag_core::ChainBindingV3::new("ab".repeat(32), [7; 32]).unwrap();
    assert!(matches!(
        rpc.work(START + STEP, claim(&foreign, 1)),
        Err(Gd08WorkError::Rejected(_))
    ));
    assert_eq!(
        rpc.work(START + STEP, |_| Err("no address".into())),
        Err(Gd08WorkError::Rejected("no address".into()))
    );
    let work = rpc.work(START + STEP, claim(binding, 1)).unwrap();
    let job = fixture
        .profile
        .prepare(&work.header, work.header.difficulty)
        .unwrap();
    let bad = (0..4_096).find(|nonce| !job.meets_target(*nonce)).unwrap();
    assert_eq!(
        rpc.submit(&Solution {
            job_id: work.job_id.clone(),
            nonce: bad,
        })
        .unwrap_err(),
        Gd08WorkError::InvalidProof
    );
    let good = solve(&fixture.profile, &work, 0);
    assert_eq!(
        rpc.submit(&Solution {
            job_id: "00".repeat(32),
            nonce: good.nonce,
        })
        .unwrap_err(),
        Gd08WorkError::Stale
    );
    assert_eq!(rpc.journal().base().unwrap(), before);
    // A bad nonce does not cost the worker its job.
    rpc.submit(&good).unwrap();

    // A clock behind the tip still gives valid work.
    let behind = rpc.work(START, claim(binding, 1)).unwrap();
    assert_eq!(behind.header.timestamp_ns, START + STEP + 1);
    rpc.submit(&solve(&fixture.profile, &behind, 0)).unwrap();
}

#[test]
fn concurrent_workers_lose_no_accepted_block() {
    let fixture = fixture();
    let startup = authenticate(&fixture.pin);
    let binding = startup.binding();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let journal =
        Gd08JournalV3::create(&path, &startup, &fixture.profile, &fixture.genesis).unwrap();
    let rpc = Gd08WorkRpc::new(journal, &fixture.profile).unwrap();
    let clock = AtomicU64::new(START);
    let accepted = AtomicU64::new(0);
    std::thread::scope(|scope| {
        for lane in 0..4 {
            let (rpc, fixture, clock, accepted) = (&rpc, &fixture, &clock, &accepted);
            scope.spawn(move || {
                for _ in 0..8 {
                    let now = clock.fetch_add(STEP, Ordering::SeqCst) + STEP;
                    let work = rpc.work(now, claim(binding, 1 + lane as u8)).unwrap();
                    // Lanes that share a job find different blocks, and all of them count.
                    let solution = solve(&fixture.profile, &work, lane);
                    match rpc.submit(&solution) {
                        Ok(solution) if solution.repeated => {}
                        Ok(_) => {
                            accepted.fetch_add(1, Ordering::SeqCst);
                        }
                        // This thread was held up while the others opened 16 newer jobs.
                        Err(Gd08WorkError::Stale) => {}
                        Err(error) => panic!("{error:?}"),
                    }
                }
            });
        }
    });
    let now = clock.load(Ordering::SeqCst) + STEP;
    let last = rpc.work(now, claim(binding, 1)).unwrap();
    rpc.submit(&solve(&fixture.profile, &last, 0)).unwrap();
    let base = rpc.journal().base().unwrap();
    // Every accepted block is on disk and, once merged, in the selected order.
    assert_eq!(base.generation, accepted.into_inner() + 1);
    assert_eq!(base.totals.score, base.generation);
    drop(rpc.into_journal());
    let reopened =
        Gd08JournalV3::open(&path, &startup, &fixture.profile, &fixture.genesis).unwrap();
    assert_eq!(reopened.base().unwrap(), base);
}

struct NoMining;

impl Gd08WorkHost for NoMining {
    fn now_ns(&self) -> u64 {
        START
    }
    fn claim(&self, _: u64) -> Result<Transaction, String> {
        Err("not a miner".into())
    }
    fn published(&self, _: &BlockEnvelopeV3) {}
}

/// The HTTP routes as a wallet sees them.
struct Wallet {
    routes: axum::Router,
    runtime: tokio::runtime::Runtime,
}

impl Wallet {
    fn new(rpc: Arc<Gd08WorkRpc<'static>>) -> Self {
        Self {
            routes: gd08_node_router(rpc, Arc::new(NoMining)),
            runtime: tokio::runtime::Runtime::new().unwrap(),
        }
    }

    fn call(&self, method: &str, uri: &str, body: &[u8]) -> (u16, serde_json::Value) {
        use tower::ServiceExt;

        let request = axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "127.0.0.1:1")
            .header("content-type", "application/octet-stream")
            .body(axum::body::Body::from(body.to_vec()))
            .unwrap();
        self.runtime.block_on(async {
            let response = self.routes.clone().oneshot(request).await.unwrap();
            let status = response.status().as_u16();
            let body = axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap();
            (status, serde_json::from_slice(&body).unwrap())
        })
    }

    fn send(&self, wire: &[u8]) -> (u16, serde_json::Value) {
        self.call("POST", "/spends", wire)
    }

    fn status(&self) -> serde_json::Value {
        let (status, body) = self.call("GET", "/status", b"");
        assert_eq!(status, 200);
        body
    }

    fn coins(&self, address: &str) -> serde_json::Value {
        let (status, coins) = self.call("GET", &format!("/coins/{address}"), b"");
        assert_eq!(status, 200);
        coins
    }
}

/// From an empty chain to a settled user spend, with the production maturity. Slow: it
/// mines the 7,200 blocks that a first reward waits for.
#[test]
#[ignore = "mines 7,200 blocks; run explicitly"]
fn a_pending_spend_is_mined_once_its_coin_matures() {
    // The router needs state that is `'static`.
    let fixture: &'static _ = Box::leak(Box::new(fixture()));
    let startup: &'static _ = Box::leak(Box::new(authenticate(&fixture.pin)));
    let binding = startup.binding();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let journal =
        Gd08JournalV3::create(&path, startup, &fixture.profile, &fixture.genesis).unwrap();
    let rpc = Arc::new(Gd08WorkRpc::new(journal, &fixture.profile).unwrap());
    let owner = Owner::new(5);
    let wallet = Wallet::new(rpc.clone());
    let mut now = START;
    let mut mine = |rpc: &Gd08WorkRpc<'_>| {
        now += STEP;
        let work = rpc
            .work(now, |height| owner.claim(height, binding))
            .unwrap();
        rpc.submit(&solve(&fixture.profile, &work, 0))
            .unwrap()
            .block
    };
    let first = mine(&rpc);
    let coin = owner.reward(&first, rpc.journal().base().unwrap().totals.reserved);
    let spend = owner.pay(&coin, 1_000, 1, binding);
    assert_eq!(wallet.send(&spend.1).0, 422);
    assert_eq!(wallet.coins(&coin.address)["count"], 0);
    while rpc.journal().base().unwrap().totals.balance == 0 {
        mine(&rpc);
    }
    assert_eq!(rpc.journal().base().unwrap().generation, 7_201);

    // The job built before the spend arrived is replaced once it is a second old.
    let before = rpc
        .work(START + 8_000 * STEP, |height| owner.claim(height, binding))
        .unwrap();
    let coins = wallet.coins(&coin.address);
    assert_eq!(
        (&coins["count"], &coins["total"]),
        (&1.into(), &coin.amount.into())
    );
    assert_eq!(coins["coins"][0]["outpoint"]["txid"], coin.outpoint.txid);
    let (status, answer) = wallet.send(&spend.1);
    assert_eq!((status, &answer["txid"]), (202, &spend.0.clone().into()));
    assert_eq!(wallet.send(&spend.1).0, 409);
    let rival = owner.pay(&coin, 2_000, 2, binding);
    assert_eq!(wallet.send(&rival.1).0, 409);
    assert_eq!(rpc.pending(), Ok(1));
    let same = rpc
        .work(START + 8_001 * STEP, |height| owner.claim(height, binding))
        .unwrap();
    assert_eq!(same, before);
    let after = rpc
        .work(START + 8_002 * STEP, |height| owner.claim(height, binding))
        .unwrap();
    assert_ne!(after, before);
    let pending = wallet.status();
    assert_eq!(pending["generation"], 7_201);
    assert_eq!(pending["fees"], 0);
    assert_eq!(pending["pending_spends"], 1);

    // A read racing publication may see either complete state, never a mix.
    let solution = solve(&fixture.profile, &after, 0);
    let start = Barrier::new(2);
    let (block, concurrent) = std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            start.wait();
            wallet.status()
        });
        start.wait();
        let block = rpc.submit(&solution).unwrap().block;
        (block, reader.join().unwrap())
    });

    // The miner can stop here. No new job or admission may refresh the pool first.
    let settled = wallet.status();
    assert_eq!(settled["generation"], 7_202);
    assert_eq!(settled["tip"], block.hash);
    assert_eq!(settled["fees"], 1_000);
    assert_eq!(settled["pending_spends"], 0);
    assert!(concurrent == pending || concurrent == settled);
    assert_eq!(rpc.pending(), Ok(0));
    assert_eq!(block.transactions.len(), 2);
    assert_eq!(block.transactions[1].txid, spend.0);
    let base = rpc.journal().base().unwrap();
    assert_eq!(base.totals.fees, 1_000);

    // A second reward matures too. Identify the spent coin and change by outpoint.
    let coins = wallet.coins(&coin.address);
    assert_eq!(coins["generation"], settled["generation"]);
    assert_eq!(coins["total"], settled["balance"]);
    let listed = coins["coins"].as_array().unwrap();
    assert_eq!(listed.len() as u64, coins["count"]);
    let spent = serde_json::to_value(&coin.outpoint).unwrap();
    assert!(listed.iter().all(|held| held["outpoint"] != spent));
    let change = listed
        .iter()
        .find(|held| held["outpoint"]["txid"] == spend.0 && held["outpoint"]["index"] == 0)
        .unwrap();
    assert_eq!(change["address"], coin.address);
    assert_eq!(change["amount"], coin.amount - 1_000);

    // The paid spend is not offered again, and the state survives a reopening.
    let next = rpc
        .work(START + 8_003 * STEP, |height| owner.claim(height, binding))
        .unwrap();
    let next = rpc
        .submit(&solve(&fixture.profile, &next, 0))
        .unwrap()
        .block;
    assert_eq!((next.transactions.len(), rpc.pending()), (1, Ok(0)));
    assert_eq!(wallet.send(&spend.1).0, 422);
    let base = rpc.journal().base().unwrap();
    let status = wallet.status();
    let coins = wallet.coins(&coin.address);
    drop(wallet);
    drop(Arc::try_unwrap(rpc).ok().unwrap());
    let reopened = Gd08JournalV3::open(&path, startup, &fixture.profile, &fixture.genesis).unwrap();
    assert_eq!(reopened.base().unwrap(), base);
    let wallet = Wallet::new(Arc::new(
        Gd08WorkRpc::new(reopened, &fixture.profile).unwrap(),
    ));
    assert_eq!(wallet.status(), status);
    assert_eq!(wallet.coins(&coin.address), coins);
}

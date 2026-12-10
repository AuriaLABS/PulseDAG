//! Daemon end-to-end evidence for the activated-v2 block-size budget (#1683,
//! review on #1688): real `pulsedagd` processes, real libp2p TCP/Noise
//! gossip, consensus-valid signed transactions, real PoW, RPC template and
//! submission.
//!
//! 1. Node 1 mines funding blocks and fan-out transactions.
//! 2. Signed spends for two full blocks are submitted to node 1.
//! 3. Node 1 mines a template from that mempool: the block is filled to the
//!    consensus budget (far above the old 64 KiB gossip limit), accepted by
//!    node 1 and relayed to nodes 2 and 3, which accept it through their own
//!    P2P validation.
//! 4. Recovery: node 2 is stopped while node 1 mines a second full block,
//!    restarts from its database and catches up; node 4 joins empty and
//!    reaches the same tip.
//!
//! Ignored by default (it starts four daemons and takes several minutes; use
//! a release build, since PoW and signature checks dominate in debug):
//! `cargo test --release -p pulsedagd --test max_block_daemon_e2e -- --ignored --nocapture`.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use pulsedag_core::block_size::{
    block_consensus_size, validate_block_size_budget, MAX_BLOCK_CONSENSUS_BYTES,
    MAX_BLOCK_TRANSACTIONS,
};
use pulsedag_core::types::{Block, OutPoint, Transaction, TxInput, TxOutput};
use pulsedag_core::{compute_block_hash_v2, compute_txid_v2, signing_message_v2};
use serde_json::{json, Value};

const CHAIN_ID: &str = "pulsedag-e2e-max-block";

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn http(port: u16, method: &str, path: &str, body: Option<&Value>) -> Value {
    let payload = body.map(|value| serde_json::to_vec(value).unwrap());
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("rpc connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/json\r\n"
    );
    if let Some(payload) = &payload {
        request.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).unwrap();
    if let Some(payload) = &payload {
        stream.write_all(payload).unwrap();
    }
    let mut response = Vec::new();
    stream.read_to_end(&mut response).unwrap();
    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("http header end");
    let head = String::from_utf8_lossy(&response[..split]).to_ascii_lowercase();
    let mut body = response[split + 4..].to_vec();
    if head.contains("transfer-encoding: chunked") {
        body = dechunk(&body);
    }
    serde_json::from_slice(&body).unwrap_or_else(|error| {
        panic!(
            "{method} {path}: invalid JSON ({error}): {}",
            String::from_utf8_lossy(&body)
        )
    })
}

fn dechunk(mut body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let line_end = body.windows(2).position(|w| w == b"\r\n").unwrap();
        let size =
            usize::from_str_radix(std::str::from_utf8(&body[..line_end]).unwrap().trim(), 16)
                .unwrap();
        if size == 0 {
            return out;
        }
        let start = line_end + 2;
        out.extend_from_slice(&body[start..start + size]);
        body = &body[start + size + 2..];
    }
}

fn ok_data(response: Value, what: &str) -> Value {
    assert_eq!(response["ok"], true, "{what}: {response}");
    response["data"].clone()
}

struct Node {
    name: &'static str,
    rpc: u16,
    p2p: u16,
    db: PathBuf,
    log: PathBuf,
    child: Option<Child>,
}

impl Node {
    fn new(dir: &Path, name: &'static str) -> Self {
        Self {
            name,
            rpc: free_port(),
            p2p: free_port(),
            db: dir.join(name).join("db"),
            log: dir.join(format!("{name}.log")),
            child: None,
        }
    }

    fn start(&mut self, bootnode: Option<&str>) {
        std::fs::create_dir_all(self.db.parent().unwrap()).unwrap();
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log)
            .unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_pulsedagd"));
        command
            .args([
                "--network",
                "private",
                "--rpc-listen",
                &format!("127.0.0.1:{}", self.rpc),
                "--p2p-listen",
                &format!("/ip4/127.0.0.1/tcp/{}", self.p2p),
            ])
            .env("PULSEDAG_CHAIN_ID", CHAIN_ID)
            .env("PULSEDAG_ROCKSDB_PATH", &self.db)
            .env("PULSEDAG_API_PROFILE", "local_dev")
            .env("PULSEDAG_ADMIN_ENABLED", "true")
            .env("PULSEDAG_P2P_MODE", "libp2p-real")
            .env("PULSEDAG_P2P_MDNS", "false")
            .env("PULSEDAG_P2P_KADEMLIA", "false")
            .env("PULSEDAG_PROTOCOL_CONSENSUS_MODE", "ghostdag_v1")
            .env("PULSEDAG_RPC_RATE_LIMIT_REQUESTS_PER_MINUTE", "1000000")
            .env("RUST_LOG", "pulsedagd=info,pulsedag_p2p=info")
            .env("RUST_LOG_STYLE", "never")
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log));
        if let Some(bootnode) = bootnode {
            command.args(["--bootnode", bootnode]);
        }
        self.child = Some(command.spawn().expect("spawn pulsedagd"));
        wait_until(
            &format!("{} rpc", self.name),
            Duration::from_secs(90),
            || {
                TcpStream::connect(("127.0.0.1", self.rpc)).is_ok()
                    && http(self.rpc, "GET", "/status", None)["ok"] == true
            },
        );
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = Command::new("kill")
                .args(["-TERM", &child.id().to_string()])
                .status();
            let deadline = Instant::now() + Duration::from_secs(30);
            while Instant::now() < deadline {
                if child.try_wait().unwrap().is_some() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn status(&self) -> Value {
        ok_data(http(self.rpc, "GET", "/status", None), "status")
    }

    fn tip(&self) -> String {
        self.status()["selected_tip"].as_str().unwrap().to_string()
    }

    fn peer_id(&self) -> String {
        let status = ok_data(http(self.rpc, "GET", "/p2p/status", None), "p2p status");
        status["peer_id"]
            .as_str()
            .or_else(|| status["local_peer_id"].as_str())
            .expect("peer id")
            .to_string()
    }

    fn bootnode(&self) -> String {
        format!("/ip4/127.0.0.1/tcp/{}/p2p/{}", self.p2p, self.peer_id())
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.stop();
    }
}

fn wait_until(what: &str, timeout: Duration, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    panic!("timed out waiting for {what}");
}

/// Ask `node` for a template, find a nonce, submit, and return the block.
fn mine(node: &Node, miner_address: &str) -> Block {
    let requested = Instant::now();
    let template = ok_data(
        http(
            node.rpc,
            "POST",
            "/mining/template",
            Some(&json!({ "miner_address": miner_address })),
        ),
        "mining template",
    );
    let template_secs = requested.elapsed().as_secs_f64();
    let template_id = template["template_id"].as_str().unwrap().to_string();
    let mut block: Block = serde_json::from_value(template["block"].clone()).unwrap();
    let adapter = pulsedag_core::pow_v2::canonical_pow_v2_adapter();
    let mut found = false;
    for nonce in 0..5_000_000u64 {
        block.header.nonce = nonce;
        let attempt = adapter
            .evaluate_header(&block.header, CHAIN_ID)
            .expect("pow evaluation");
        if attempt.comparison == pulsedag_core::PowTargetComparison::MeetsTarget {
            found = true;
            break;
        }
    }
    assert!(found, "no nonce found");
    block.hash = compute_block_hash_v2(&block.header, CHAIN_ID).unwrap();
    let submitting = Instant::now();
    let submitted = http(
        node.rpc,
        "POST",
        "/mining/submit",
        Some(&json!({ "template_id": template_id, "block": block })),
    );
    let data = ok_data(submitted, "mining submit");
    assert!(
        data["accepted"] == true || data["result"] == "accepted",
        "submit not accepted: {data}"
    );
    if block.transactions.len() > 100 {
        println!(
            "  {}: template {template_secs:.1}s, submit and accept {:.1}s",
            node.name,
            submitting.elapsed().as_secs_f64()
        );
    }
    block
}

struct Key {
    private: String,
    public: String,
    address: String,
}

fn key() -> Key {
    let (private, public, address) = pulsedag_crypto::generate_keypair();
    Key {
        private,
        public,
        address,
    }
}

fn signed(
    key: &Key,
    inputs: Vec<OutPoint>,
    outputs: Vec<TxOutput>,
    fee: u64,
    nonce: u64,
) -> Transaction {
    let mut transaction = Transaction {
        txid: String::new(),
        version: pulsedag_core::TRANSACTION_VERSION_V2,
        inputs: inputs
            .into_iter()
            .map(|previous_output| TxInput {
                previous_output,
                public_key: key.public.clone(),
                signature: String::new(),
            })
            .collect(),
        outputs,
        fee,
        nonce,
    };
    let message = signing_message_v2(&transaction, CHAIN_ID).unwrap();
    let signature = pulsedag_crypto::sign_message(&key.private, &message).unwrap();
    for input in &mut transaction.inputs {
        input.signature = signature.clone();
    }
    transaction.txid = compute_txid_v2(&transaction, CHAIN_ID).unwrap();
    transaction
}

fn submit_tx(node: &Node, transaction: &Transaction) {
    let response = http(
        node.rpc,
        "POST",
        "/tx/submit",
        Some(&json!({ "transaction": transaction })),
    );
    ok_data(response, &format!("tx submit {}", transaction.txid));
}

fn block_on(node: &Node, hash: &str) -> Option<Value> {
    let response = http(node.rpc, "GET", &format!("/blocks/{hash}"), None);
    (response["ok"] == true).then(|| response["data"].clone())
}

#[test]
#[ignore = "starts four pulsedagd processes; run explicitly for evidence"]
fn max_budget_signed_block_is_accepted_relayed_and_recovered_by_daemons() {
    let dir = std::env::temp_dir().join(format!("pulsedag-max-block-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    println!(
        "logs and databases: {} (kept with PULSEDAG_E2E_KEEP=1)",
        dir.display()
    );

    let mut n1 = Node::new(&dir, "n1");
    n1.start(None);
    let boot = n1.bootnode();
    let mut n2 = Node::new(&dir, "n2");
    n2.start(Some(&boot));
    // Node 3 keeps node 1 connected while node 2 is down: the template RPC
    // refuses to serve a node with no peers.
    let mut n3 = Node::new(&dir, "n3");
    n3.start(Some(&boot));
    for node in [&n2, &n3] {
        wait_until(
            &format!("{} connected", node.name),
            Duration::from_secs(60),
            || {
                node.status()["peer_summary"]
                    .as_str()
                    .is_some_and(|summary| !summary.starts_with("peer_count=0"))
            },
        );
    }

    let owner = key();
    // 1. Funding blocks (one miner key each, so their coinbases differ), then
    //    fan-outs to many small spendable outputs.
    let funding_blocks = 60;
    let outputs_per_fan_out: u64 = 24;
    let mut fan_outs = Vec::new();
    for round in 0..funding_blocks {
        let miner = key();
        let funding = mine(&n1, &miner.address);
        let reward = &funding.transactions[0];
        let reward_amount = reward.outputs[0].amount;
        assert!(
            reward_amount > outputs_per_fan_out * 2,
            "reward {reward_amount}"
        );
        fan_outs.push(signed(
            &miner,
            vec![OutPoint {
                txid: reward.txid.clone(),
                index: 0,
            }],
            (0..outputs_per_fan_out)
                .map(|_| TxOutput {
                    address: owner.address.clone(),
                    amount: 2,
                })
                .collect(),
            reward_amount - outputs_per_fan_out * 2,
            round,
        ));
    }
    println!("mined {funding_blocks} funding blocks");
    for fan_out in &fan_outs {
        submit_tx(&n1, fan_out);
    }
    let fan_out_block = mine(&n1, &owner.address);
    for fan_out in &fan_outs {
        assert!(fan_out_block
            .transactions
            .iter()
            .any(|transaction| transaction.txid == fan_out.txid));
    }

    // 2. Signed spends for two full blocks.
    let mut spends = Vec::new();
    for fan_out in &fan_outs {
        for index in 0..outputs_per_fan_out {
            let spend = signed(
                &owner,
                vec![OutPoint {
                    txid: fan_out.txid.clone(),
                    index: index as u32,
                }],
                vec![TxOutput {
                    address: owner.address.clone(),
                    amount: 1,
                }],
                1,
                10_000 + spends.len() as u64,
            );
            submit_tx(&n1, &spend);
            spends.push(spend);
        }
    }
    println!("submitted {} signed spends", spends.len());
    // Let transaction relay settle (inbound queues drained and mempools
    // unchanged), so the block's own latency is measured. The outbound
    // transaction relay budget does not forward every spend, so peers may
    // hold only part of them; blocks then carry transactions peers lack.
    let relay = Instant::now();
    let mut previous = Vec::new();
    let mut stable_checks = 0;
    wait_until(
        "transaction relay to settle",
        Duration::from_secs(600),
        || {
            let mut counts = Vec::new();
            let mut drained = true;
            for node in [&n1, &n2, &n3] {
                let mempool = ok_data(http(node.rpc, "GET", "/mempool", None), "mempool");
                let p2p = ok_data(http(node.rpc, "GET", "/p2p/status", None), "p2p status");
                counts.push(mempool["transaction_count"].as_u64().unwrap());
                drained &= p2p["inbound_queue"]["queued_events"] == 0;
            }
            stable_checks = if drained && counts == previous {
                stable_checks + 1
            } else {
                0
            };
            previous = counts;
            stable_checks >= 4
        },
    );
    println!(
        "  transaction relay settled after {:.1}s; mempool sizes n1/n2/n3 {previous:?}",
        relay.elapsed().as_secs_f64()
    );

    // 3. A template from that mempool is filled to the budget; nodes 2 and
    //    3 accept it from gossip.
    let started = Instant::now();
    let first = mine(&n1, &owner.address);
    report_full_block("first", &first, &spends);
    for node in [&n2, &n3] {
        wait_until(
            &format!("{} accepts the first max block", node.name),
            Duration::from_secs(300),
            || node.tip() == first.hash,
        );
        println!(
            "  {} accepted the first max block {:.1}s after the template request",
            node.name,
            started.elapsed().as_secs_f64()
        );
    }

    // 4a. Recovery by block fetch: node 2 is down while node 1 mines a second
    //     full block, then restarts from its database and catches up.
    n2.stop();
    let restart_tip = first.hash.clone();
    let second = mine(&n1, &owner.address);
    report_full_block("second", &second, &spends);
    let restarted = Instant::now();
    n2.start(Some(&boot));
    println!("  n2 restarted from its database at tip {}", n2.tip());
    assert!(n2.tip() == restart_tip || n2.tip() == second.hash);
    wait_until(
        "restarted n2 recovers the second max block",
        Duration::from_secs(300),
        || n2.tip() == second.hash,
    );
    println!(
        "  n2 recovered the second max block {:.1}s after restart",
        restarted.elapsed().as_secs_f64()
    );
    // 4b. Recovery from nothing: a new node joins and reaches the same tip.
    let mut n4 = Node::new(&dir, "n4");
    let joined = Instant::now();
    n4.start(Some(&boot));
    wait_until(
        "n4 recovers the second max block",
        Duration::from_secs(300),
        || n4.tip() == second.hash,
    );
    println!(
        "  n4 (new, empty) reached the tip {:.1}s after start",
        joined.elapsed().as_secs_f64()
    );
    for node in [&n1, &n2, &n3, &n4] {
        let status = node.status();
        let p2p = ok_data(http(node.rpc, "GET", "/p2p/status", None), "p2p status");
        println!(
            "{}: tip {} height {} blocks {}; inbound_queue {}; oversized_rejected {}",
            node.name,
            status["selected_tip"],
            status["best_height"],
            status["block_count"],
            p2p["inbound_queue"],
            p2p["inbound_oversized_rejected_total"]
        );
        assert_eq!(status["selected_tip"], second.hash.as_str());
        assert!(
            block_on(node, &first.hash).is_some(),
            "{} lacks the first block",
            node.name
        );
        assert!(
            block_on(node, &second.hash).is_some(),
            "{} lacks the second block",
            node.name
        );
    }
    if std::env::var_os("PULSEDAG_E2E_KEEP").is_none() {
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Check that `block` was filled to the budget: valid, above the old 64 KiB
/// gossip limit, and no further pending spend would have fit.
fn report_full_block(label: &str, block: &Block, spends: &[Transaction]) {
    let wire = serde_json::to_vec(block).unwrap().len();
    let size = block_consensus_size(block);
    println!(
        "{label} max block {}: {} transactions, consensus size {size} of {MAX_BLOCK_CONSENSUS_BYTES}, block JSON {wire} bytes",
        block.hash,
        block.transactions.len()
    );
    validate_block_size_budget(block).unwrap();
    assert!(block.transactions.len() <= MAX_BLOCK_TRANSACTIONS);
    assert!(wire > 64 * 1024, "block must exceed the old gossip limit");
    let included: std::collections::HashSet<_> = block
        .transactions
        .iter()
        .map(|tx| tx.txid.as_str())
        .collect();
    let pending = spends
        .iter()
        .find(|spend| !included.contains(spend.txid.as_str()))
        .expect("spends remain for a later block");
    let empty = Block {
        hash: block.hash.clone(),
        header: block.header.clone(),
        transactions: vec![],
    };
    let one = Block {
        transactions: vec![pending.clone()],
        ..empty.clone()
    };
    let next_size = size + block_consensus_size(&one) - block_consensus_size(&empty);
    assert!(
        next_size > MAX_BLOCK_CONSENSUS_BYTES,
        "a pending spend would still fit"
    );
}

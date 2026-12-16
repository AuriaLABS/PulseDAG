//! Shared harness for daemon end-to-end tests: real `pulsedagd` processes on
//! the activated-v2 protocol, a minimal HTTP client, local PoW and v2
//! signing.
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use pulsedag_core::types::{Block, OutPoint, Transaction, TxInput, TxOutput};
use pulsedag_core::{compute_block_hash_v2, compute_txid_v2, signing_message_v2};
use serde_json::{json, Value};

pub const CHAIN_ID: &str = "pulsedag-e2e-max-block";

pub fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

pub fn http(port: u16, method: &str, path: &str, body: Option<&Value>) -> Value {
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

pub fn dechunk(mut body: &[u8]) -> Vec<u8> {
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

pub fn ok_data(response: Value, what: &str) -> Value {
    assert_eq!(response["ok"], true, "{what}: {response}");
    response["data"].clone()
}

pub struct Node {
    pub name: &'static str,
    pub rpc: u16,
    pub p2p: u16,
    pub db: PathBuf,
    pub log: PathBuf,
    pub child: Option<Child>,
}

impl Node {
    pub fn new(dir: &Path, name: &'static str) -> Self {
        Self {
            name,
            rpc: free_port(),
            p2p: free_port(),
            db: dir.join(name).join("db"),
            log: dir.join(format!("{name}.log")),
            child: None,
        }
    }

    pub fn start(&mut self, bootnode: Option<&str>) {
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

    pub fn stop(&mut self) {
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

    pub fn status(&self) -> Value {
        ok_data(http(self.rpc, "GET", "/status", None), "status")
    }

    pub fn tip(&self) -> String {
        self.status()["selected_tip"].as_str().unwrap().to_string()
    }

    pub fn peer_id(&self) -> String {
        let status = ok_data(http(self.rpc, "GET", "/p2p/status", None), "p2p status");
        status["peer_id"]
            .as_str()
            .or_else(|| status["local_peer_id"].as_str())
            .expect("peer id")
            .to_string()
    }

    pub fn bootnode(&self) -> String {
        format!("/ip4/127.0.0.1/tcp/{}/p2p/{}", self.p2p, self.peer_id())
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn wait_until(what: &str, timeout: Duration, mut done: impl FnMut() -> bool) {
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
pub fn mine(node: &Node, miner_address: &str) -> Block {
    try_mine(node, miner_address).expect("mining template unavailable")
}

/// Like [`mine`], but `None` when the node refuses a template.
pub fn try_mine(node: &Node, miner_address: &str) -> Option<Block> {
    let requested = Instant::now();
    let response = http(
        node.rpc,
        "POST",
        "/mining/template",
        Some(&json!({ "miner_address": miner_address })),
    );
    if response["ok"] != true && response["error"]["code"] == "MINING_TEMPLATE_UNAVAILABLE" {
        return None;
    }
    let template = ok_data(response, "mining template");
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
    Some(block)
}

pub struct Key {
    pub private: String,
    pub public: String,
    pub address: String,
}

pub fn key() -> Key {
    let (private, public, address) = pulsedag_crypto::generate_keypair();
    Key {
        private,
        public,
        address,
    }
}

pub fn signed(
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

pub fn submit_tx(node: &Node, transaction: &Transaction) {
    let response = http(
        node.rpc,
        "POST",
        "/tx/submit",
        Some(&json!({ "transaction": transaction })),
    );
    ok_data(response, &format!("tx submit {}", transaction.txid));
}

pub fn block_on(node: &Node, hash: &str) -> Option<Value> {
    let response = http(node.rpc, "GET", &format!("/blocks/{hash}"), None);
    (response["ok"] == true).then(|| response["data"].clone())
}

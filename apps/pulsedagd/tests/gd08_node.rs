#![cfg(feature = "pulsehash-study")]
//! The built daemon as a GD-08 study node: signed identity, mining, wallet routes, crash
//! and restart.

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::Path,
    process::{Child, Command, Output, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

use pulsedag_core::{
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    header_v3::BlockHeaderV3,
    hybrid_authorization::sign_hybrid,
    ml_dsa_65,
    pow_v3::pulsehash_cpu_study::CpuProfile,
    pqc::{encode_hybrid_public_key_v1, encode_hybrid_signature_v1, pq_address_from_commitment_v1},
    pulsehash_startup_study::D8StartupPin,
    ChainBindingV3,
};
use serde_json::{json, Value};

#[path = "gd08_node/executable.rs"]
mod executable;

const SPEC: &str = "70347c83b67766b02625b5d289c86b4b654600e40d6f2d925cc3f94eab150783";
const WORK: &str = "bae71ee5ef63b7321725a516a1fbe81dc095787b2676572e2995d34fe9dae37c";
// Public test key for the seed [73; 32].
const ED_PUBLIC: &str = "772c8a442b7db06e166cfbc1ccbcbcde6f3eba76a4e98ef3ffc519502237d6ef";
/// Generous: it only bounds a hang.
const PATIENCE: Duration = Duration::from_secs(60);

#[path = "gd08_node/peers.rs"]
mod peers;

/// Write the local pin and three signed profiles, two of them altered. Returns the chain.
fn documents(dir: &Path) -> String {
    let study: Value = serde_json::from_str(include_str!(
        "../../../docs/fixtures/pulsehash_v1_1_k32_settlement.json"
    ))
    .unwrap();
    let digest = |hex: &str| hex::decode(hex).unwrap().try_into().unwrap();
    let (chain, config) = (
        study["chain"].as_str().unwrap(),
        study["config"].as_str().unwrap(),
    );
    let start = study["start"].as_u64().unwrap();
    let genesis = dormant_native_genesis_envelope_v3_ns(chain, start).unwrap();
    let pin = D8StartupPin::new(
        ChainBindingV3::new(chain, digest(&genesis.hash)).unwrap(),
        digest(SPEC),
        digest(WORK),
        digest(config),
        start,
    )
    .unwrap();
    let (pq, secret) = ml_dsa_65::keygen_from_seed(&[89; 32]);
    let local = json!({
        "chain_id": chain, "genesis": genesis.hash, "genesis_timestamp_ns": start,
        "algorithm_digest": SPEC, "work_rule_digest": WORK, "config_digest": config,
        "authority": encode_hybrid_public_key_v1(&hex::decode(ED_PUBLIC).unwrap(), &pq).unwrap(),
    });
    fs::write(dir.join("pin.json"), local.to_string()).unwrap();
    let signature = sign_hybrid(&[73; 32], &secret, pin.payload()).unwrap();
    for file in ["signed.json", "bad-ed.json", "bad-pq.json"] {
        let mut signature = signature.clone();
        match file {
            "bad-ed.json" => signature.ed25519[0] ^= 1,
            "bad-pq.json" => signature.ml_dsa_65[0] ^= 1,
            _ => {}
        }
        let signed = json!({
            "payload": hex::encode(pin.payload()),
            "signature":
                encode_hybrid_signature_v1(&signature.ed25519, &signature.ml_dsa_65).unwrap(),
        });
        fs::write(dir.join(file), signed.to_string()).unwrap();
    }
    chain.to_owned()
}

fn command(dir: &Path, signed: &str, address: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pulsedagd"));
    command
        .current_dir(dir)
        // The command must return before the daemon configuration is read.
        .env("PULSEDAG_PROTOCOL_CONSENSUS_MODE", "invalid-mode")
        .args(["--gd08-study", "pin.json", signed, "history", address])
        .arg(pq_address_from_commitment_v1(&[5; 32]));
    command
}

struct Node {
    child: Child,
    address: String,
    ready: String,
    lines: mpsc::Receiver<String>,
}

impl Node {
    fn start(dir: &Path, address: &str) -> Self {
        Self::start_with(dir, address, &[])
    }

    fn start_with(dir: &Path, address: &str, network: &[&str]) -> Self {
        let mut child = command(dir, "signed.json", address)
            .args(network)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (sender, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let ready = lines.recv_timeout(PATIENCE).expect("node did not start");
        let address = ready.split(' ').nth(1).unwrap().to_owned();
        assert!(ready.starts_with("GD08_STUDY_READY "), "{ready}");
        Self {
            child,
            address,
            ready,
            lines,
        }
    }

    fn request(&self, head: &str, host: &str, kind: &str, body: &[u8]) -> (u16, String) {
        let mut stream = TcpStream::connect(&self.address).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        write!(
            stream,
            "{head} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Type: {kind}\r\n\
             Content-Length: {}\r\n\r\n",
            body.len()
        )
        .unwrap();
        stream.write_all(body).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, body.to_owned())
    }

    fn get(&self, path: &str) -> Value {
        let (status, body) = self.request(&format!("GET {path}"), &self.address, "text/plain", b"");
        assert_eq!(status, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    }

    fn mine(&self, profile: &CpuProfile) -> String {
        self.solve(profile, &self.work(), 0)
    }

    /// A node with peers gives out work once one of them is connected.
    fn work(&self) -> Value {
        let deadline = Instant::now() + PATIENCE;
        while self.request("GET /", &self.address, "", b"").0 == 503 {
            assert!(Instant::now() < deadline, "no work");
            std::thread::sleep(Duration::from_millis(20));
        }
        self.get("/")
    }

    /// Submit the first solution of `work` from nonce `first` on.
    fn solve(&self, profile: &CpuProfile, work: &Value, first: u64) -> String {
        let header: BlockHeaderV3 = serde_json::from_value(work["header"].clone()).unwrap();
        let job = profile.prepare(&header, header.difficulty).unwrap();
        let nonce = (first..u64::MAX)
            .find(|nonce| job.meets_target(*nonce))
            .unwrap();
        let solution = json!({ "job_id": work["job_id"], "nonce": nonce }).to_string();
        let (status, hash) = self.request(
            "POST /",
            &self.address,
            "application/json",
            solution.as_bytes(),
        );
        assert_eq!(status, 201, "{hash}");
        hash
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn refused(output: Output, reason: &str) {
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains(reason), "expected {reason:?}, got {error}");
    assert!(output.stdout.is_empty());
}

#[test]
fn identity_and_address_are_checked_before_anything_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    documents(dir);
    let loopback = "127.0.0.1:0";
    for signed in ["bad-ed.json", "bad-pq.json"] {
        refused(
            command(dir, signed, loopback).output().unwrap(),
            "failed local pin authentication",
        );
    }
    refused(
        command(dir, "signed.json", "0.0.0.0:0").output().unwrap(),
        "only listens on a loopback address",
    );
    refused(
        command(dir, "signed.json", loopback)
            .arg("--network")
            .output()
            .unwrap(),
        "usage: GD-08 study node",
    );
    assert!(!dir.join("history").exists());
}

#[test]
fn a_node_mines_answers_wallets_and_survives_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let chain = documents(dir);
    let profile = CpuProfile::new(&chain).unwrap();
    let node = Node::start(dir, "127.0.0.1:0");
    let status = node.get("/status");
    assert_eq!(
        (&status["generation"], &status["score"]),
        (&json!(0), &json!(0))
    );
    assert_eq!(status["chain_id"], chain);

    let mined: Vec<_> = (0..4).map(|_| node.mine(&profile)).collect();
    let status = node.get("/status");
    assert_eq!(status["tip"], mined[3]);
    assert_eq!(
        (&status["generation"], &status["score"]),
        (&json!(4), &json!(4))
    );
    // Nothing is spendable before maturity.
    assert_eq!(status["issued"], status["reserved"]);
    let coins = node.get(&format!(
        "/coins/{}",
        pq_address_from_commitment_v1(&[5; 32])
    ));
    assert_eq!((&coins["count"], &coins["total"]), (&json!(0), &json!(0)));

    let binary = "application/octet-stream";
    for (host, kind, expected) in [
        (node.address.as_str(), binary, 422),
        (node.address.as_str(), "text/plain", 415),
        ("rebound.example:80", binary, 403),
    ] {
        assert_eq!(
            node.request("POST /spends", host, kind, b"junk").0,
            expected
        );
    }
    assert_eq!(
        node.request("GET /", "rebound.example", "text/plain", b"")
            .0,
        403
    );
    assert_eq!(node.get("/status")["pending_spends"], 0);

    // Every block is announced once it is on disk.
    for hash in &mined {
        let line = node.lines.recv_timeout(PATIENCE).unwrap();
        assert!(
            line.starts_with(&format!("GD08_STUDY_BLOCK {hash} ")),
            "{line}"
        );
    }

    // A second node cannot open the same history, and the first keeps working.
    refused(
        command(dir, "signed.json", "127.0.0.1:0").output().unwrap(),
        "GD-08 history",
    );
    node.mine(&profile);
    let before = node.get("/status");
    let address = node.address.clone();
    drop(node);

    // Killed without notice: the next start replays the same state on the same port.
    #[allow(unused_mut)]
    let mut node = Node::start(dir, &address);
    assert!(node.ready.contains("generation=5"), "{}", node.ready);
    assert_eq!(node.get("/status"), before);
    node.mine(&profile);
    let verify = || {
        Command::new(env!("CARGO_BIN_EXE_pulsedagd"))
            .current_dir(dir)
            .args(["--gd08-verify", "pin.json", "signed.json", "history"])
            .output()
            .unwrap()
    };
    // Not while a node uses it.
    refused(verify(), "GD-08 history");

    #[cfg(unix)]
    {
        let id = node.child.id().to_string();
        assert!(Command::new("kill").arg(&id).status().unwrap().success());
        assert!(node.child.wait().unwrap().success());
        let last = std::iter::from_fn(|| node.lines.recv_timeout(PATIENCE).ok()).last();
        assert_eq!(last.as_deref(), Some("GD08_STUDY_STOPPED"));
        let verified = verify();
        assert!(verified.status.success());
        assert!(String::from_utf8_lossy(&verified.stdout)
            .starts_with("GD08_STUDY_VERIFIED generation=6 "));
    }
}

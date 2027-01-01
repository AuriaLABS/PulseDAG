#![cfg(feature = "pulsehash-study")]
//! The built GD-08 wallet against a scripted node. The finished spend is checked with the
//! same function that a node uses.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Output, Stdio},
    sync::{Arc, Mutex},
};

use pulsedag_core::{
    compute_txid_v3,
    pow_v3::K32_SETTLEMENT_CHAIN,
    pqc::pq_address_from_commitment_v1,
    spend_authorization_v3::authorize_spend_v3,
    tx_v3_bin::decode_transaction_v3_bin,
    types::{OutPoint, Utxo},
    ChainBindingV3,
};
use pulsedag_wallet::{
    derive_wallet_key_from_seed, encrypt_wallet_seed, wallet_seed_from_mnemonic, SecretString,
    WalletDerivationBranch, WalletKeystoreFile, WalletNetworkContext,
};
use serde_json::{json, Value};

const GENESIS: &str = "2f37698e62394c0a894b9613825aa2a2961c2d8a54c9f1a02461c274711fb73f";
const WORDS: &str =
    "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
const OTHER_WORDS: &str =
    "legal winner thank year wave sausage worth useful legal winner thank yellow";
const PASSWORD: &str = "gd08-wallet-test";
const PDG: u64 = 100_000_000;

fn keystore(path: &Path, chain: &str) {
    let seed = wallet_seed_from_mnemonic(&SecretString::new(WORDS), None).unwrap();
    let network = WalletNetworkContext::new("gd08-study", chain).unwrap();
    let anchor =
        derive_wallet_key_from_seed(&seed, &network, 0, WalletDerivationBranch::Receive, 0)
            .unwrap();
    let password = SecretString::new(PASSWORD);
    let envelope =
        encrypt_wallet_seed("gd08-study", chain, anchor.address(), &seed, &password).unwrap();
    let file = WalletKeystoreFile::try_acquire(path).unwrap();
    file.create_new(&envelope).unwrap();
}

fn wallet(dir: &Path, args: &[&str], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pulsedag-wallet-gd08"))
        .current_dir(dir)
        // Must be ignored: spends go straight to the node.
        .env("http_proxy", "http://127.0.0.1:1")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A refused command may exit without reading it.
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    child.wait_with_output().unwrap()
}

fn accepted(output: Output) -> Value {
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{error}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn refused(output: Output, reason: &str) {
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success() && output.stdout.is_empty());
    assert!(error.contains(reason), "expected {reason:?}, got {error}");
    assert!(!error.contains(PASSWORD) && !error.contains("abandon"));
}

#[derive(Default)]
struct Script {
    genesis: String,
    coins: Vec<Utxo>,
    answer: (u16, Value),
    /// Bodies sent to `/spends`.
    spends: Vec<Vec<u8>>,
}

fn node(script: Arc<Mutex<Script>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = BufReader::new(stream.unwrap());
            let (mut head, mut length) = (String::new(), 0);
            stream.read_line(&mut head).unwrap();
            loop {
                let mut line = String::new();
                stream.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            stream.read_exact(&mut body).unwrap();
            let mut script = script.lock().unwrap();
            let path = head.split(' ').nth(1).unwrap();
            let (status, answer) = if path == "/status" {
                let genesis = &script.genesis;
                (
                    200,
                    json!({ "chain_id": K32_SETTLEMENT_CHAIN, "genesis": genesis }),
                )
            } else if let Some(address) = path.strip_prefix("/coins/") {
                let owned = script.coins.iter().filter(|coin| coin.address == address);
                let total: u64 = owned.map(|coin| coin.amount).sum();
                // Also list a coin of somebody else, as a faulty node could.
                let coins = &script.coins;
                (
                    200,
                    json!({ "count": coins.len(), "total": total, "coins": coins }),
                )
            } else {
                assert_eq!(path, "/spends");
                script.spends.push(body);
                script.answer.clone()
            };
            let answer = answer.to_string();
            write!(
                stream.get_mut(),
                "HTTP/1.1 {status} X\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{answer}",
                answer.len()
            )
            .unwrap();
        }
    });
    url
}

fn coin(byte: u8, address: &str, amount: u64) -> Utxo {
    Utxo {
        outpoint: OutPoint {
            txid: hex::encode([byte; 32]),
            index: 0,
        },
        address: address.to_owned(),
        amount,
        coinbase: true,
        height: 1,
    }
}

#[test]
fn a_payment_needs_a_backup_and_is_valid_for_the_network() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    keystore(&dir.join("wallet.json"), K32_SETTLEMENT_CHAIN);
    let secret = format!("{PASSWORD}\n");
    let address = accepted(wallet(
        dir,
        &["address", "--keystore", "wallet.json"],
        &secret,
    ));
    let address = address["address"].as_str().unwrap();
    let recipient = pq_address_from_commitment_v1(&[7; 32]);

    let script = Arc::new(Mutex::new(Script {
        genesis: GENESIS.into(),
        coins: vec![
            coin(1, address, 2 * PDG),
            coin(2, &recipient, 90 * PDG),
            coin(3, address, 5 * PDG),
            coin(4, address, 3 * PDG),
        ],
        ..Script::default()
    }));
    let url = node(script.clone());
    let sign = |amount: &str, out: &str| {
        let args = [
            "sign",
            "--keystore",
            "wallet.json",
            "--to",
            &recipient,
            "--amount-pdg",
            amount,
            "--fee-pdg",
            "0.5",
            "--node",
            &url,
            "--out",
            out,
        ];
        wallet(dir, &args, &secret)
    };

    // No spend before the recovery words have been proven.
    refused(sign("6", "pay.json"), "run verify-backup before spending");
    let verify = ["verify-backup", "--keystore", "wallet.json"];
    let wrong = format!("{PASSWORD}\n{OTHER_WORDS}\n");
    assert!(!wallet(dir, &verify, &wrong).status.success());
    refused(sign("6", "pay.json"), "run verify-backup before spending");
    accepted(wallet(dir, &verify, &format!("{PASSWORD}\n{WORDS}\n")));

    let balance = accepted(wallet(
        dir,
        &["balance", "--address", address, "--node", &url],
        "",
    ));
    assert_eq!(balance["spendable_pdg"], "10.00000000");

    refused(sign("9.6", "pay.json"), "atoms are spendable");
    refused(sign("0", "pay.json"), "invalid payment amount");
    assert!(!dir.join("pay.json").exists());
    let signed = accepted(sign("6", "pay.json"));
    assert_eq!(signed["change_pdg"], "1.50000000");
    refused(sign("6", "pay.json"), "exists");

    // The largest coins of this key pay, and a node would accept the result.
    let file: Value =
        serde_json::from_slice(&std::fs::read(dir.join("pay.json")).unwrap()).unwrap();
    let wire = hex::decode(file["wire"].as_str().unwrap()).unwrap();
    let genesis: [u8; 32] = hex::decode(GENESIS).unwrap().try_into().unwrap();
    let binding = ChainBindingV3::new(K32_SETTLEMENT_CHAIN, genesis).unwrap();
    let mut tx = decode_transaction_v3_bin(&wire).unwrap();
    tx.txid = compute_txid_v3(&tx, &binding).unwrap();
    let view = script.lock().unwrap().coins.clone().into_iter();
    let view = view.map(|coin| (coin.outpoint.clone(), coin)).collect();
    let _ = authorize_spend_v3(&tx, &binding, &view, &Default::default()).unwrap();
    assert_eq!(tx.txid, signed["txid"]);
    let spent: Vec<_> = tx
        .inputs
        .iter()
        .map(|input| &input.previous_output.txid)
        .collect();
    assert_eq!(spent, [&hex::encode([3; 32]), &hex::encode([4; 32])]);
    let paid: Vec<_> = tx
        .outputs
        .iter()
        .map(|out| (out.address.as_str(), out.amount))
        .collect();
    assert_eq!(
        paid,
        [(recipient.as_str(), 6 * PDG), (address, PDG * 3 / 2)]
    );

    // Nothing was sent yet. A file can be sent again.
    assert!(script.lock().unwrap().spends.is_empty());
    let send = || wallet(dir, &["send", "--spend", "pay.json", "--node", &url], "");
    script.lock().unwrap().answer = (202, json!({ "txid": tx.txid }));
    accepted(send());
    script.lock().unwrap().answer = (409, json!({ "error": "DuplicateWitness" }));
    refused(send(), "DuplicateWitness");
    script.lock().unwrap().answer = (202, json!({ "txid": "another" }));
    refused(send(), "other than the one described");
    assert_eq!(script.lock().unwrap().spends, vec![wire; 3]);

    // Another network is refused before anything is signed or sent.
    script.lock().unwrap().genesis = hex::encode([9; 32]);
    refused(sign("6", "other.json"), "another network");
    refused(send(), "another network");
    assert_eq!(script.lock().unwrap().spends.len(), 3);
}

#[test]
fn other_chains_remote_nodes_and_secret_arguments_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    keystore(&dir.join("other.json"), "another-chain");
    let secret = format!("{PASSWORD}\n");
    refused(
        wallet(dir, &["address", "--keystore", "other.json"], &secret),
        "belongs to chain another-chain",
    );
    for url in [
        "http://192.0.2.1:80",
        "http://localhost:80",
        "https://127.0.0.1:80",
    ] {
        refused(
            wallet(dir, &["balance", "--address", "pulseq1", "--node", url], ""),
            "--node must be",
        );
    }
    refused(
        wallet(dir, &["address", "--password", PASSWORD], ""),
        "unexpected argument",
    );
}

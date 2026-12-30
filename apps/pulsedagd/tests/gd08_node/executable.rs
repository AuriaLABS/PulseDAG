//! Both study commands use the same local documents and a disposable history.

use std::{net::SocketAddr, path::Path, process::Output, time::Duration};

use serde_json::json;
use tokio::process::Command;

use super::{documents, refused, Node, PATIENCE};

async fn miner(dir: &Path, node: &Node, profile: &str) -> Output {
    let address: SocketAddr = node.address.parse().unwrap();
    assert!(address.ip().is_loopback() && address.port() != 0);
    let binary = std::env::var_os("PULSEDAG_GD08_TEST_MINER").unwrap();
    assert!(Path::new(&binary).is_absolute());
    let mut command = Command::new(binary);
    command.kill_on_drop(true).current_dir(dir).args([
        "--gd08-study",
        "pin.json",
        profile,
        node.address.as_str(),
        "1",
        "3",
    ]);
    // Let the miner report its own 90-second deadline before killing a hung process.
    tokio::time::timeout(Duration::from_secs(120), command.output())
        .await
        .expect("miner stalled")
        .unwrap()
}

#[tokio::test]
#[ignore = "CI supplies the separately built pulsedag-miner binary"]
async fn daemon_and_miner_reopen_the_same_history() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let chain = documents(dir);
    let mut node = Node::start(dir, "127.0.0.1:0");
    let mut state = node.get("/status");
    assert_eq!(state["chain_id"], chain);
    assert_eq!(state["generation"], 0);
    assert_eq!(state["tip"], state["genesis"]);

    for bad in ["bad-ed.json", "bad-pq.json"] {
        let output = miner(dir, &node, bad).await;
        refused(output, "failed D=8 startup authentication");
    }
    assert_eq!(node.get("/status"), state);

    for generation in 1..=2_u64 {
        let work = node.get("/");
        assert_eq!(work["chain_id"], chain);
        assert_eq!(work["header"]["parents"], json!([state["tip"]]));
        let output = miner(dir, &node, "signed.json").await;
        assert!(output.status.success(), "{output:?}");
        let receipt = String::from_utf8(output.stdout).unwrap();
        let next = node.get("/status");
        let tip = next["tip"].as_str().unwrap();
        assert_eq!(receipt.trim(), format!("GD08_STUDY_RECEIPT {tip}"));
        assert_ne!(next["tip"], state["tip"]);
        assert_eq!(next["generation"], generation);
        assert_eq!(next["score"], generation);
        assert_eq!(next["issued"], next["reserved"]);
        let line = node.lines.recv_timeout(PATIENCE).unwrap();
        let expected = format!("GD08_STUDY_BLOCK {tip} height={generation} transactions=1");
        assert_eq!(line, expected);

        // Kill and reap the daemon. Reopen its history on a fresh loopback port.
        drop(node);
        node = Node::start(dir, "127.0.0.1:0");
        state = node.get("/status");
        assert_eq!(state, next);
    }
}

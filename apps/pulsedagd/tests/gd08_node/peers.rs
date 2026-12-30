//! Three daemons in a line, A - B - C, that reach the same state.

use super::*;

/// Nobody listens there, so only the other side dials.
const NOWHERE: &str = "127.0.0.1:1";

fn peer_id(dir: &Path) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_pulsedagd"))
        .current_dir(dir)
        .args(["--gd08-peer-id", "p2p.key"])
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// Start a node with peers. Returns its P2P address too.
fn networked(dir: &Path, listen: &str, peers: &[String]) -> (Node, String) {
    let mut network = vec!["p2p.key", listen];
    network.extend(peers.iter().map(String::as_str));
    let node = Node::start_with(dir, "127.0.0.1:0", &network);
    let line = node.lines.recv_timeout(PATIENCE).unwrap();
    let port = line
        .strip_prefix("GD08_STUDY_PEERS /ip4/127.0.0.1/tcp/")
        .unwrap_or_else(|| panic!("{line}"))
        .to_owned();
    (node, format!("127.0.0.1:{port}"))
}

/// Wait until every node has `blocks` blocks, and compare their whole state.
fn agree(nodes: &[&Node], blocks: usize) -> Value {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let states: Vec<_> = nodes.iter().map(|node| node.get("/status")).collect();
        if states.iter().all(|state| state["generation"] == blocks) {
            assert!(
                states.iter().all(|state| *state == states[0]),
                "{states:#?}"
            );
            return states[0].clone();
        }
        assert!(Instant::now() < deadline, "{blocks} blocks: {states:#?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn nodes_relay_catch_up_and_agree_after_a_crash() {
    let dirs = [(); 3].map(|()| tempfile::tempdir().unwrap());
    let [a, b, c] = [0, 1, 2].map(|n| dirs[n].path());
    let chain = documents(a);
    documents(b);
    documents(c);
    let profile = CpuProfile::new(&chain).unwrap();
    let ids = [a, b, c].map(peer_id);
    assert_eq!(ids[0], peer_id(a), "the key is kept");

    let outer = [0, 2].map(|n| format!("{}@{NOWHERE}", ids[n]));
    let (node_b, address) = networked(b, "127.0.0.1:0", &outer);
    let middle = [format!("{}@{address}", ids[1])];
    let (mut node_a, _) = networked(a, "127.0.0.1:0", &middle);
    for _ in 0..6 {
        node_a.mine(&profile);
    }
    // C starts late and gets the history of A from B.
    let (mut node_c, _) = networked(c, "127.0.0.1:0", &middle);
    agree(&[&node_a, &node_b, &node_c], 6);

    // Both ends mine at once. Every block is relayed and counts for everyone.
    std::thread::scope(|scope| {
        for node in [&mut node_a, &mut node_c] {
            let profile = &profile;
            scope.spawn(move || (0..12).for_each(|_| drop(node.mine(profile))));
        }
    });
    agree(&[&node_a, &node_b, &node_c], 30);

    // B dies. The ends still solve the work that they gave out, and diverge until B is
    // back. Alone, they give out no more.
    let open = [&node_a, &node_c].map(|node| (node, node.get("/")));
    drop(node_b);
    for (node, work) in &open {
        for first in (0..4).map(|n| n * 1_000_000) {
            node.solve(&profile, work, first);
        }
        assert_eq!(node.get("/status")["generation"], 34);
        let deadline = Instant::now() + PATIENCE;
        while node.request("GET /", &node.address, "", b"").0 != 503 {
            assert!(Instant::now() < deadline, "work without a peer");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let (node_b, _) = networked(b, &address, &outer);
    agree(&[&node_a, &node_b, &node_c], 38);
    // The next block merges all eight tips.
    node_b.mine(&profile);
    let state = agree(&[&node_a, &node_b, &node_c], 39);
    assert_eq!(state["score"], 39, "{state}");
}

#[test]
fn bad_peer_settings_are_refused_before_anything_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    documents(dir);
    let own = peer_id(dir);
    let other = tempfile::tempdir().unwrap();
    let other = peer_id(other.path());
    for (address, peers, reason) in [
        ("0.0.0.0:0", vec![format!("{other}@{NOWHERE}")], "loopback"),
        (
            "127.0.0.1:0",
            vec![format!("{other}@192.0.2.1:9")],
            "loopback",
        ),
        ("127.0.0.1:0", vec![format!("junk@{NOWHERE}")], "peer ID"),
        (
            "127.0.0.1:0",
            vec![format!("{own}@{NOWHERE}")],
            "its own peer",
        ),
        ("127.0.0.1:0", vec![], "usage"),
    ] {
        let mut command = command(dir, "signed.json", "127.0.0.1:0");
        command.args(["p2p.key", address]).args(peers);
        refused(command.output().unwrap(), reason);
    }
    assert!(!dir.join("history").exists());
}

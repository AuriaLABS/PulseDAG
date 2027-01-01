#!/usr/bin/env python3
"""Exercise the built GD-08 daemon, CPU miner and wallet on loopback.

Run from the repository root with the debug binaries built as in POW-01.
The Rust fixture prepares 7,200 real blocks with a test clock. From there
only the CLI processes and the node's HTTP interface advance the history.
"""
import contextlib
import http.client
import json
import os
from pathlib import Path
import re
import secrets
import select
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
BIN = (Path(os.environ.get("CARGO_TARGET_DIR", "target")) / "debug").resolve()
# Public BIP-39 example, as in the wallet integration tests. Never use live funds.
WORDS = "abandon " * 11 + "about"
UNIT = 100_000_000
FEE = 1_000


def check(ok, reason):
    if not ok:
        raise RuntimeError(reason)


def amount(atoms):
    return f"{atoms // UNIT}.{atoms % UNIT:08d}"


def run(home, binary, *args, stdin="", rejection=None):
    out = subprocess.run([BIN / binary, *args], cwd=home, input=stdin,
                         capture_output=True, text=True, timeout=120)
    if rejection is not None:
        check(out.returncode > 0 and not out.stdout and rejection in out.stderr,
              f"{binary} {args[0]} did not reject with {rejection}")
        return None
    check(out.returncode == 0, f"{binary} {args[0]} exited with {out.returncode}")
    return out.stdout.strip()


def prepare(home, payer, later):
    case = "executable::prepare_wallet_history"
    result = subprocess.run(
        ["cargo", "test", "--locked", "-p", "pulsedag-rpc", "--features",
         "pulsehash-study", "--test", "gd08_loopback", case, "--", "--ignored", "--exact"],
        env=dict(os.environ, GD08_TEST_HOME=str(home), GD08_TEST_PAYER=payer,
                 GD08_TEST_LATER=later), cwd=ROOT, timeout=900, text=True, stdout=subprocess.PIPE)
    print(result.stdout, flush=True)
    check(result.returncode == 0 and f"test {case} ... ok" in result.stdout.splitlines()
          and "1 passed; 0 failed; 0 ignored" in result.stdout, "history setup did not pass")


def line(pipe, timeout):
    deadline = time.monotonic() + timeout
    data = bytearray()
    while len(data) < 4096:
        remaining = deadline - time.monotonic()
        check(remaining > 0 and select.select([pipe], [], [], remaining)[0], "daemon stalled")
        byte = os.read(pipe.fileno(), 1)
        check(byte, "daemon exited before responding")
        if byte == b"\n":
            return data.decode().strip()
        data.extend(byte)
    raise RuntimeError("oversized daemon message")


@contextlib.contextmanager
def daemon(home, rewards):
    with subprocess.Popen([BIN / "pulsedagd", "--gd08-study", "pin.json", "signed.json",
                           "history", "127.0.0.1:0", rewards], cwd=home,
                          stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, bufsize=0) as child:
        try:
            ready = re.fullmatch(
                r"GD08_STUDY_READY 127\.0\.0\.1:(\d+) generation=(\d+) tip=([0-9a-f]{64})",
                line(child.stdout, 600))
            check(ready and 0 < int(ready[1]) <= 65535, "unexpected listener")
            port = int(ready[1])

            def get(path):
                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=60)
                try:
                    conn.request("GET", path)
                    response = conn.getresponse()
                    check(response.status == 200, f"node refused {path}")
                    return json.loads(response.read(1_048_576))
                finally:
                    conn.close()

            status = get("/status")
            check(int(ready[2]) == status["generation"] and ready[3] == status["tip"],
                  "startup announcement differs from journal")
            yield get, f"http://127.0.0.1:{port}", child.stdout
        finally:
            if child.poll() is None:
                child.kill()
            child.wait(timeout=30)


def exercise(root):
    vector = json.loads((ROOT / "docs/fixtures/pulsehash_v1_1_k32_settlement.json").read_text())
    # The independent vector has a different fee and DAG. Compare economic scores.
    supply = {edge["score"]: edge["issued"] for edge in vector["edges"]}

    def wallet(*args, **kwargs):
        raw = run(root, "pulsedag-wallet-gd08", *args, **kwargs)
        return None if raw is None else json.loads(raw)

    def restore(name, passphrase=""):
        path = root / name
        secret = secrets.token_hex(24) + "\n"
        material = secret + WORDS + "\n" + passphrase + "\n"
        run(root, "pulsedag-wallet", "restore", "--keystore", path,
            "--network-profile", "gd08-study", "--chain-id", vector["chain"], stdin=material)
        return path, secret, material

    def receipt_path(path):
        return path.with_name(path.name + ".backup-verified-hybrid-v2.json")

    def verify_backup(path, material):
        verified = wallet("verify-backup", "--keystore", path, stdin=material)
        receipt = receipt_path(path)
        check(verified["verified"] is True and Path(verified["receipt"]) == receipt,
              "backup verification failed")
        return receipt

    def wallet_addresses(path, secret):
        return [wallet("address", "--keystore", path, "--index", str(i),
                       stdin=secret)["address"] for i in range(3)]

    store, password, recovery = restore("test.json")
    verify_backup(store, recovery)
    addresses = wallet_addresses(store, password)
    check(len(set(addresses)) == 3, "repeated wallet address")
    home = root / "node"
    prepare(home, addresses[0], addresses[2])

    def state(height, fees, pending=0):
        status = get("/status")
        check(status["chain_id"] == vector["chain"] and status["genesis"] == vector["genesis"],
              "unexpected study identity")
        check(status["generation"] == status["score"] == height, "wrong generation or score")
        check(status["balance"] + status["reserved"] == status["issued"], "supply mismatch")
        if height <= 7202:
            check(status["issued"] == supply[height], "issuance differs from the K=32 vector")
        check(status["fees"] == fees, f"wrong fees at {height}")
        check(status["pending_spends"] == pending, f"wrong pending count at {height}")
        return status

    def coins(index):
        address = addresses[index]
        balance = wallet("balance", "--address", address, "--node", url)
        view = get("/coins/" + address)
        check(balance["address"] == address and balance["coins"] == view["count"]
              and balance["spendable_pdg"] == amount(view["total"]), "wallet balance mismatch")
        check(len(view["coins"]) == view["count"]
              and sum(c["amount"] for c in view["coins"]) == view["total"], "coin mismatch")
        check(all(c["address"] == address for c in view["coins"]), "coin belongs to another address")
        return view

    def mine(height, fees, count, previous_job=None):
        prior = get("/status")
        work = get("/")
        # The daemon can cache a template for one second after admission.
        deadline = time.monotonic() + 15
        while previous_job is not None and work["job_id"] == previous_job:
            check(time.monotonic() < deadline, "template did not pick up the payment")
            time.sleep(0.1)
            work = get("/")
        check(work["chain_id"] == vector["chain"] and work["header"]["parents"] == [prior["tip"]],
              "template does not extend the local tip")
        receipt = run(home, "pulsedag-miner", "--gd08-study", "pin.json", "signed.json",
                      url.removeprefix("http://"), "0", "1")
        # No new work, peer or admission may refresh the pool before this read.
        settled = state(height, fees)
        tip = settled["tip"]
        check(re.fullmatch("[0-9a-f]{64}", tip) and tip != prior["tip"]
              and height == prior["generation"] + 1, "unexpected tip or generation")
        check(receipt == f"GD08_STUDY_RECEIPT {tip}", "miner receipt mismatch")
        expected = f"GD08_STUDY_BLOCK {tip} height={height} transactions={count}"
        check(line(pipe, 60) == expected, "daemon publication mismatch")
        print(f"GD08 settled generation={height} fees={fees} pending=0 tip={tip}", flush=True)
        return settled

    def sign(sender, recipient, value, path, rejection=None):
        return wallet("sign", "--keystore", store, "--index", str(sender),
                      "--to", addresses[recipient], "--amount-pdg", amount(value),
                      "--fee-pdg", amount(FEE), "--node", url, "--out", path,
                      stdin=password, rejection=rejection)

    def send(path, rejection=None):
        return wallet("send", "--spend", path, "--node", url, rejection=rejection)

    def pay(sender, recipient, value, path, height, fees):
        previous_job = get("/")["job_id"]
        before = state(height - 1, fees)
        source, target = coins(sender), coins(recipient)
        check(source["count"] == 1, "expected one funding coin")
        spent = source["coins"][0]["outpoint"]
        change = source["total"] - value - FEE
        signed = sign(sender, recipient, value, path)
        check(signed["from"] == addresses[sender] and signed["to"] == addresses[recipient]
              and signed["amount_pdg"] == amount(value) and signed["fee_pdg"] == amount(FEE)
              and signed["change_pdg"] == amount(change) and signed["sent"] is False,
              "wrong payment terms")
        check(get("/status") == before, "signing changed the node")
        txid = signed["txid"]
        check(send(path)["txid"] == txid, "different transaction accepted")
        send(path, "409 ")
        check(state(height - 1, fees, 1) == dict(before, pending_spends=1),
              "admission changed the ledger")
        settled = mine(height, fees + FEE, 2, previous_job)
        views = [coins(i) for i in range(3)]
        check(all(v["generation"] == height for v in views), "stale coin list")
        check(views[sender]["total"] == change and views[recipient]["total"] == target["total"] + value,
              "wrong payment or change")
        check(sum(v["total"] for v in views) == settled["balance"], "unreconciled wallet balances")
        check(all(c["outpoint"] != spent for v in views for c in v["coins"]), "input still live")
        outputs = sorted((c["outpoint"]["index"], i, c["amount"]) for i, v in enumerate(views)
                         for c in v["coins"] if c["outpoint"]["txid"] == txid)
        check(outputs == [(0, recipient, value), (1, sender, change)], "wrong settlement outputs")
        return settled, views, txid

    with daemon(home, addresses[2]) as (get, url, pipe):
        before = state(7200, 0)
        check(before["tip"] == (home / "tip.txt").read_text(), "wrong history")
        check(before["balance"] == coins(0)["total"] == coins(1)["total"] == 0, "early reward")
        sign(0, 1, UNIT, "early.json", "atoms are spendable")
        check(not (root / "early.json").exists(), "signed an immature reward")
        mature = mine(7201, 0, 1)
        check(coins(0)["total"] == mature["balance"] == 366_296_897, "wrong first reward")
        saved, views, first = pay(0, 1, UNIT, "payment.json", 7202, 0)

    # Same words and chain, but a different BIP-39 passphrase produces a valid
    # receipt for a different identity. Only copy that public receipt.
    other, _, other_material = restore("other.json", "gd08-other-identity")
    foreign = verify_backup(other, other_material)
    store, password, recovery = restore("restored.json")
    check(wallet_addresses(store, password) == addresses, "restored wallet addresses differ")
    misplaced = receipt_path(store)
    with misplaced.open("xb") as target:
        target.write(foreign.read_bytes())

    # Abrupt stop, new daemon, same disk state, no other node to refill it.
    with daemon(home, addresses[2]) as (get, url, pipe):
        check(get("/status") == saved, "state changed after restart")
        check([coins(i) for i in range(3)] == views, "coins changed after restart")
        send("payment.json", "422 ")
        check(get("/status") == saved, "replayed payment changed the node")
        # The restored key has funds, but the wrong receipt must block signing.
        sign(1, 0, UNIT // 2, "return.json", "receipt does not match unlocked wallet identity")
        check(not (root / "return.json").exists(), "foreign receipt allowed a signed file")
        check(get("/status") == saved, "rejected signature changed the node")
        misplaced.unlink()
        verify_backup(store, recovery)
        _, _, second = pay(1, 0, UNIT // 2, "return.json", 7203, FEE)
        check(first != second, "repeated payment id")
        print("PASS GD08 wallet: restored addresses, foreign receipt rejected, return payment settled")


if __name__ == "__main__":
    os.umask(0o077)
    with tempfile.TemporaryDirectory(prefix="gd08-") as directory:
        exercise(Path(directory).resolve())
    print("PASS GD08 daemon miner wallet: 3 receipts, 2 payments, restart, replay rejected")

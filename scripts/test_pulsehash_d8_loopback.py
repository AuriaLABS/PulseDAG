"""Pair a test-only loopback daemon with an independent CPU miner process."""
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import tempfile
import time

import pulsehash_mixed_study as study
import pulsehash_d8_pair as pairs

ROOT = Path(__file__).resolve().parents[1]
FIXTURE = ROOT / "docs/fixtures/pulsehash_v1_1_atomic_d8.json"


def job_id(pins):
    """Commit generation, history and the nonce-zero canonical block ID."""
    base = pins["pins"][0]
    draft = dict(pins["successors"][0]["header"], nonce=0)
    block = hashlib.sha256(study.canonical_header(draft, pins["chain"], True)).hexdigest()
    data = (b"PulseDAG/PulseHash-D8/nonce-job-study/v1\0"
            + base["generation"].to_bytes(8, "little")
            + bytes.fromhex(base["commitment"]) + block.encode("ascii"))
    return hashlib.sha3_256(data).hexdigest()


def binary(package, target):
    args = ["cargo", "test", "--locked", "-p", package, "--features", "pulsehash-study",
            "--test", target, "--no-run", "--message-format=json-render-diagnostics"]
    result = subprocess.run(args, cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True)
    records = (json.loads(line) for line in result.stdout.splitlines() if line.startswith("{"))
    paths = [r["executable"] for r in records if r["reason"] == "compiler-artifact"
             and r["target"]["name"] == target and r.get("executable")]
    if len(paths) != 1:
        raise RuntimeError(f"expected a single {target} test executable")
    return Path(paths[0]).resolve(strict=True)


def marker(output, label):
    values = re.findall(rf"\b{label} ([0-9a-f]{{64}})\b", output)
    if len(values) != 1 or "test result: ok. 1 passed; 0 failed;" not in output:
        raise RuntimeError(f"expected one successful {label} test")
    return values[0]


def exchange(server, miner, root, job, *, step=None, previous=None, profile=None,
             trusted=None, header=None):
    flags = ["--ignored", "--exact", "--nocapture", "--test-threads=1"]
    env = dict(os.environ, PULSEDAG_D8_TEST_TOKEN=secrets.token_hex(32))
    test, worker_test = "loopback::serve_and_recover", "mine_and_submit"
    if step is not None:
        env["PULSEDAG_D8_STEP"] = str(step)
        env["PULSEDAG_D8_PROFILE"] = profile
        test = "maturity::serve_and_recover"
        worker_test = "mine_stream" if step == "stream" else "mine_maturity"
    (root / "port").unlink(missing_ok=True)
    worker_root = root / f"worker-{step}"
    worker_root.mkdir()
    if trusted is not None:
        (worker_root / "trusted.json").write_text(json.dumps(trusted, separators=(",", ":")))
    with subprocess.Popen([server, *flags, test], cwd=root,
                          env=env, text=True, stdout=subprocess.PIPE) as node:
        try:
            deadline = time.monotonic() + 30
            while not (root / "port").is_file():
                if node.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError("loopback daemon failed before binding")
                time.sleep(0.05)
            port = int((root / "port").read_text())
            if not 0 < port < 65536:
                raise RuntimeError("bad loopback port")
            worker = dict(env, PULSEDAG_D8_TEST_PORT=str(port))
            if job is not None:
                worker["PULSEDAG_D8_TEST_JOB"] = job
            if header is not None:
                worker["PULSEDAG_D8_TEST_HEADER"] = json.dumps(dict(header, nonce=0))
            if previous is not None:
                worker["PULSEDAG_D8_PREVIOUS"] = previous
            result = subprocess.run([miner, *flags, worker_test], cwd=worker_root,
                                    env=worker, stdout=subprocess.PIPE, text=True, timeout=60)
            print(result.stdout, end="")
            result.check_returncode()
            node.wait(timeout=30)
        finally:
            if node.poll() is None:
                node.kill()
            output, _ = node.communicate()
            print(output, end="")
        if node.returncode:
            raise RuntimeError(f"loopback daemon failed with {node.returncode}")
    receipt = marker(result.stdout, "D8_ACK")
    if receipt != marker(output, "D8_RECOVERED"):
        raise RuntimeError("acknowledged block differs from the reopened generation")
    return receipt, result.stdout + "\n" + output


def run_pair(server, miner, pins):
    with tempfile.TemporaryDirectory(prefix="pulsehash-d8-") as directory:
        root = Path(directory)
        receipt, _ = exchange(server, miner, root, job_id(pins))
        if receipt not in {b["hash"] for b in pins["successors"]}:
            raise RuntimeError("unexpected winning block")
        print(f"PASS D8 loopback receipt matches durable tip {receipt}")


def replay_commitments(blocks, pins, generation, k):
    """Rebuild the fork order from parent edges, then append the selected suffix."""
    chain, genesis = pins["chain"], pins["genesis"]
    depth, width = {3: (1, 5), 32: (5, 8)}[k]
    join = width * depth + 1
    ids = [genesis] + [b["hash"] for b in blocks]
    if ids[join] != pins["join"] or len(set(ids)) != len(ids):
        raise RuntimeError("unexpected maturity fork")
    parents, past = [[]], [{0}]
    for i, body in enumerate(blocks[:join], 1):
        group = [ids.index(p, 0, i) for p in body["header"]["parents"]]
        parents.append(group)
        past.append({i}.union(*(past[p] for p in group)))
    arms = [list(range(i, i + depth)) for i in range(1, join, depth)]
    selected = min(arms, key=lambda a: ids[a[-1]])
    others = sorted((a for a in arms if a != selected), key=lambda a: ids[a[0]])
    blue = set(selected).union(*others[:k // depth])
    spine = [0, *selected, join]
    rows = []
    prefix = study.order_digest(chain, ids, spine, parents, past, blue, rows=rows)
    if len(rows) != join or ("order" in pins and prefix != pins["order"]):
        raise RuntimeError("unexpected maturity prefix order")
    order = hashlib.sha256(b"PulseDAG:UNAPPROVED:GD08:authenticated-order-kernel:v1")
    order.update(study.le(len(chain)) + chain.encode() + study.le(len(spine) + len(blocks) - join))
    anchor = 0
    rows.insert(0, (0, genesis, "Selected"))
    for i in range(join + 1, len(ids)):
        if blocks[i - 1]["header"]["parents"] != [ids[i - 1]]:
            raise RuntimeError("non-linear maturity suffix")
        rows.append((i, ids[i], "Selected"))
    for _, name, role in rows:
        tag = ("MergeBlue", "MergeRed", "Selected").index(role)
        order.update(study.le(len(name)) + name.encode() + study.le(anchor) + bytes([tag]))
        anchor += role == "Selected"
    history = hashlib.sha3_256(b"PulseDAG/PulseHash-D8/history-study/v1\0")
    history.update(len(chain).to_bytes(4, "little") + chain.encode() + genesis.encode())
    history.update(study.le(generation) + ids[-1].encode() + len(blocks).to_bytes(4, "little"))
    history.update("".join(sorted(ids[1:])).encode())
    return dict(chain=chain, genesis=genesis, generation=generation, eligible_only=True,
                history=history.hexdigest(), order=order.hexdigest())


def maturity_id(view, edge, header):
    draft = dict(header, nonce=0)
    digest = hashlib.sha256(study.canonical_header(draft, view["chain"], True)).hexdigest()
    job = hashlib.sha3_256(b"PulseDAG/PulseHash-D8/maturity-job/v2\0")
    job.update(study.le(view["generation"]))
    for value in (view["history"], view["order"], edge["root"], digest):
        job.update(value.encode())
    for field in ("score", "balance", "reserved", "issued", "fees"):
        job.update(study.le(edge[field]))
    return job.hexdigest()


def maturity_jobs(blocks, pins, count):
    edges = pins.get("eligible_only", pins)["edges"]
    if len(blocks) != count or [b["hash"] for b in blocks[-3:]] != [e["tip"] for e in edges]:
        raise RuntimeError("unexpected maturity exchange")
    k = {7203: 3, 7207: 32}[count]
    views = [replay_commitments(blocks[:count-2+i], pins, i+1, k) for i in range(3)]
    for step, block in enumerate(blocks[-2:]):
        job = maturity_id(views[step], edges[step], block["header"])
        yield job, block, views[step], views[step + 1]


def check_views(stdout, before, after):
    for name, view in (("BASE", before), ("DURABLE", after)):
        found = re.findall(rf"\bD8_{name} (\{{[^\n]*\}})", stdout)
        if len(found) != 1 or json.loads(found[0]) != view:
            raise RuntimeError(f"maturity {name} differs from independent replay")


def run_stream(server, miner, path, pins, profile):
    # Two 50 ms gaps change the target of the signed child. Only the opening
    # and local proposals go to the server. Keep all expected work here.
    raw = path.read_bytes()
    cases = pairs.generate(raw)
    blocks = json.loads(raw)[:-3] + [cases["opening"]]
    fast = cases["fast"]
    proposals = [dict(timestamp_ns=b["header"]["timestamp_ns"], transactions=b["transactions"])
                 for b in (fast["release"], fast["signed"])]
    k, lane = {"k3": (3, 1), "k32": (32, 0)}[profile]
    before = replay_commitments(blocks, pins, 1, k)
    trusted = dict(opening=blocks, commitments=before, proposals=proposals)
    with tempfile.TemporaryDirectory(prefix="pulsehash-stream-") as directory:
        root = Path(directory)
        (root / "exchange.json").write_text(json.dumps(blocks, separators=(",", ":")))
        (root / "proposals.json").write_text(json.dumps(proposals))
        receipt, stdout = exchange(server, miner, root, None, step="stream", profile=profile,
                                   trusted=trusted)
    answers = [json.loads(v) for v in re.findall(r"\bD8_MINED (\{[^\n]*\})", stdout)]
    positions = re.findall(r"\bD8_POSITION (\d+) ([0-9a-f]{64})\b", stdout)
    checks = re.findall(r"\bD8_LOCAL (\d+) ([0-9a-f]{64}) ([0-9a-f]{8}) 7\b", stdout)
    if len(answers) != 2 or len(positions) != 2 or len(checks) != 2:
        raise RuntimeError("expected two distinct stream positions")
    chain = pins["chain"]
    matrix = study.chain_matrix(chain)
    edges = pins.get("eligible_only", pins)["edges"]
    view = before
    for step, (body, answer) in enumerate(zip((fast["release"], fast["signed"]), answers)):
        h = dict(body["header"], parents=[blocks[-1]["hash"]], nonce=0)
        job = maturity_id(view, edges[step], h)
        if checks[step] != (str(step + 1), job, f"{h['difficulty']:08x}"):
            raise RuntimeError("worker preflight differs from independent history and target")
        pre = study.canonical_header(h, chain, False)
        search = range(lane, 4096, 2) if step == 0 else range(4096)
        for nonce in search:
            if int.from_bytes(study.digest(matrix, pre, nonce), "big") <= study.target(h["difficulty"]):
                break
        else:
            raise RuntimeError("no valid stream nonce")
        h["nonce"] = nonce
        tip = study.sha(study.canonical_header(h, chain, True)).hex()
        expected = dict(chain=chain, solution=dict(job_id=job, nonce=nonce), header=h, tip=tip)
        if answer != expected or tip == body["hash"] or positions[step] != (str(7201 + step), tip):
            raise RuntimeError("continuous job, proof or recovered position differs from replay")
        blocks.append(dict(body, hash=tip, header=h))
        view = replay_commitments(blocks, pins, step + 2, k)
    check_views(stdout, before, view)
    if receipt != blocks[-1]["hash"] or blocks[-1]["header"]["difficulty"] != 0x207e5c90:
        raise RuntimeError("unexpected stream tip or target")
    print(f"PASS D8 stream {profile} two jobs one issuer retarget 207e5c90 durable tip {receipt}")
    print(f"PASS D8 worker {profile} two local replays checked 14 rejected offers")


def run_maturity(server, miner, profile):
    fixture, script, count, label = {
        "k3": ("pulsehash_v1_1_maturity_d8.json", "pulsehash_d8_maturity.py", 7203, "D8"),
        "k32": ("pulsehash_v1_1_k32_settlement.json", "pulsehash_k32_settlement.py", 7207, "D8 K=32"),
    }[profile]
    pins = json.loads((study.FIXTURES / fixture).read_text())
    with tempfile.TemporaryDirectory(prefix="pulsehash-maturity-") as directory:
        root = Path(directory)
        path = root / "exchange.json"
        generator = ROOT / "scripts" / script
        subprocess.run([sys.executable, generator, "--exchange", path], check=True)
        previous = None
        jobs = maturity_jobs(json.loads(path.read_text()), pins, count)
        for step, (job, block, before, after) in enumerate(jobs):
            receipt, stdout = exchange(server, miner, root, job, step=step, previous=previous,
                                       profile=profile, header=block["header"])
            check_views(stdout, before, after)
            answers = re.findall(r"D8_SOLUTION (\{[^\n]*\})", stdout)
            if len(answers) != 1 or receipt != block["hash"]:
                raise RuntimeError("missing or unexpected maturity receipt")
            if json.loads(answers[0]) != {"job_id": job, "nonce": block["header"]["nonce"]}:
                raise RuntimeError("CPU solution differs from independently mined block")
            previous = answers[0]
            print(f"PASS D8 journal job {profile} {7201 + step} history and order {job}")
            print(f"PASS {label} maturity loopback {7201 + step} durable tip {receipt}")
        run_stream(server, miner, path, pins, profile)


if __name__ == "__main__":
    pins = json.loads(FIXTURE.read_text())
    if sys.argv[1:] == ["--job-id"]:
        print(job_id(pins))
    elif sys.argv[1:]:
        raise SystemExit("expected no arguments or --job-id")
    else:
        server = binary("pulsedagd", "pulsehash_atomic_d8")
        miner = binary("pulsedag-miner", "pulsehash_d8_loopback")
        run_pair(server, miner, pins)
        run_maturity(server, miner, "k3")
        run_maturity(server, miner, "k32")

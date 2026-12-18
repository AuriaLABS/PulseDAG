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


def exchange(server, miner, root, job, *, step=None, previous=None, profile=None):
    flags = ["--ignored", "--exact", "--nocapture", "--test-threads=1"]
    env = dict(os.environ, PULSEDAG_D8_TEST_TOKEN=secrets.token_hex(32))
    test, worker_test = "loopback::serve_and_recover", "mine_and_submit"
    if step is not None:
        env["PULSEDAG_D8_STEP"] = str(step)
        env["PULSEDAG_D8_PROFILE"] = profile
        test, worker_test = "maturity::serve_and_recover", "mine_maturity"
    (root / "port").unlink(missing_ok=True)
    worker_root = root / f"worker-{step}"
    worker_root.mkdir()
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
            worker = dict(env, PULSEDAG_D8_TEST_PORT=str(port), PULSEDAG_D8_TEST_JOB=job)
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
    return receipt, result.stdout


def run_pair(server, miner, pins):
    with tempfile.TemporaryDirectory(prefix="pulsehash-d8-") as directory:
        root = Path(directory)
        receipt, _ = exchange(server, miner, root, job_id(pins))
        if receipt not in {b["hash"] for b in pins["successors"]}:
            raise RuntimeError("unexpected winning block")
        print(f"PASS D8 loopback receipt matches durable tip {receipt}")


def maturity_jobs(blocks, pins, count):
    edges = pins.get("eligible_only", pins)["edges"]
    if len(blocks) != count or [b["hash"] for b in blocks[-3:]] != [e["tip"] for e in edges]:
        raise RuntimeError("unexpected maturity exchange")
    for step, block in enumerate(blocks[-2:]):
        draft = dict(block["header"], nonce=0)
        digest = hashlib.sha256(study.canonical_header(draft, pins["chain"], True)).hexdigest()
        yield f'maturity-v1/{edges[step]["score"]}/{digest}', block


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
        for step, (job, block) in enumerate(maturity_jobs(json.loads(path.read_text()), pins, count)):
            receipt, stdout = exchange(server, miner, root, job, step=step, previous=previous, profile=profile)
            answers = re.findall(r"D8_SOLUTION (\{[^\n]*\})", stdout)
            if len(answers) != 1 or receipt != block["hash"]:
                raise RuntimeError("missing or unexpected maturity receipt")
            if json.loads(answers[0]) != {"job_id": job, "nonce": block["header"]["nonce"]}:
                raise RuntimeError("CPU solution differs from independently mined block")
            previous = answers[0]
            print(f"PASS {label} maturity loopback {7201 + step} durable tip {receipt}")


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

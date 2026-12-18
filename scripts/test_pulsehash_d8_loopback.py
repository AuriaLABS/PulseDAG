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


def run_pair(server, miner, pins):
    flags = ["--ignored", "--exact", "--nocapture", "--test-threads=1"]
    with tempfile.TemporaryDirectory(prefix="pulsehash-d8-") as directory:
        root = Path(directory)
        env = dict(os.environ, PULSEDAG_D8_TEST_TOKEN=secrets.token_hex(32))
        with subprocess.Popen([server, *flags, "loopback::serve_and_recover"], cwd=root,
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
                worker = dict(env, PULSEDAG_D8_TEST_PORT=str(port), PULSEDAG_D8_TEST_JOB=job_id(pins))
                result = subprocess.run([miner, *flags, "mine_and_submit"], cwd=root,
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
        recovered = marker(output, "D8_RECOVERED")
        if receipt != recovered or receipt not in {b["hash"] for b in pins["successors"]}:
            raise RuntimeError("acknowledged block differs from the reopened generation")
        print(f"PASS D8 loopback receipt matches durable tip {receipt}")


if __name__ == "__main__":
    pins = json.loads(FIXTURE.read_text())
    if sys.argv[1:] == ["--job-id"]:
        print(job_id(pins))
    elif sys.argv[1:]:
        raise SystemExit("expected no arguments or --job-id")
    else:
        run_pair(binary("pulsedagd", "pulsehash_atomic_d8"),
                 binary("pulsedag-miner", "pulsehash_d8_loopback"), pins)

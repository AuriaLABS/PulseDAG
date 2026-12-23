"""Collect the two daemon logs for one #1684 run, never RocksDB's *.log files."""

import argparse
import json
from pathlib import Path
import re
import shutil


TEST = "victim_sheds_under_flood_and_converges_in_the_same_process"
PAIR = re.compile(r"^held parent ([0-9a-f]{64}) child ([0-9a-f]{64})$", re.M)
ANSI = re.compile(r"\x1b\[[0-9;]*m")
RECEIVED = re.compile(r'\bevent="peer_block_received"\s+block_hash=([0-9a-f]{64})(?=\s|$)')
TIMEOUT = "timed out waiting for victim fetches the held parent through a registered request"


def collect(scratch, evidence, run):
    prefix = f"run-{run}"
    output = (evidence / f"{prefix}.log").read_text(errors="replace")
    dirs = [p for p in scratch.iterdir() if re.fullmatch(r"pulsedag-saturation-e2e-[0-9]+", p.name)]
    pair = PAIR.findall(output)
    hashes = {}
    if len(pair) == 1 and pair[0][0] != pair[0][1]:
        hashes = dict(zip(("parent", "child"), pair[0]))
    nodes = {}
    if len(dirs) == 1 and not dirs[0].is_symlink() and dirs[0].is_dir():
        dest = evidence / f"{prefix}-nodes"
        dest.mkdir()
        for name in ("n1", "n2"):
            path = dirs[0] / f"{name}.log"
            if path.is_symlink() or not path.is_file() or not path.stat().st_size:
                continue
            saved = shutil.copyfile(path, dest / path.name)
            counts = dict.fromkeys(hashes, 0)
            with saved.open(errors="replace") as log:
                for line in log:
                    if "peer_block_received" not in line:
                        continue
                    event = RECEIVED.search(ANSI.sub("", line))
                    if event:
                        for role, digest in hashes.items():
                            if digest == event[1]:
                                counts[role] += 1
            nodes[name] = counts

    # These are observations only. A payload log cannot prove the registered
    # response was consumed or replace any of the assertions in the Rust test.
    if len(nodes) != 2 or not hashes:
        stage = "incomplete_evidence"
    elif not nodes["n2"]["child"]:
        stage = "victim_child_not_observed"
    elif not nodes["n2"]["parent"]:
        stage = "victim_parent_not_observed"
    elif TIMEOUT in output:
        stage = "registered_request_timeout"
    elif f"test {TEST} ..." in output and "test result: ok. 1 passed; 0 failed;" in output:
        stage = "passed"
    else:
        stage = "test_incomplete_or_failed"
    result = {
        "run": run,
        "stage": stage,
        "registered_request_timeout": TIMEOUT in output,
        "hashes": hashes,
        "peer_block_received": nodes,
    }
    (evidence / f"{prefix}-evidence.json").write_text(json.dumps(result, indent=2) + "\n")
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scratch", type=Path)
    parser.add_argument("evidence", type=Path)
    parser.add_argument("run", type=int)
    args = parser.parse_args()
    report = collect(args.scratch, args.evidence, args.run)
    print(json.dumps(report))
    raise SystemExit(0 if report["stage"] == "passed" else 1)

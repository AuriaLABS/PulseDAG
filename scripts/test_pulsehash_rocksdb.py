#!/usr/bin/env python3
"""Reproduce the offline Rust core and RocksDB exchange in one temporary directory."""

import os
from pathlib import Path
import subprocess
import tempfile

from pulsehash_rocksdb_accounting import check_restored


ROOT = Path(__file__).resolve().parents[1]


def main():
    with tempfile.TemporaryDirectory(prefix="pulsehash-rocksdb-") as directory:
        work = Path(directory)
        (work / "source").mkdir()
        (work / "restored").mkdir()
        steps = (
            ("pulsedag-core", "pulsehash_rocksdb_fixture_exchange", "source", "PASS fixture export"),
            ("pulsedag-storage", "pulsehash_rocksdb_restart_exchange", "storage", "PASS RocksDB profile"),
            ("pulsedag-core", "pulsehash_rocksdb_fixture_exchange", "restored", "PASS disk replay"),
        )
        for package, test, phase, marker in steps:
            env = dict(
                os.environ, PULSEHASH_ROCKSDB_EXCHANGE=directory,
                PULSEHASH_ROCKSDB_PHASE=phase,
            )
            result = subprocess.run(
                ["cargo", "test", "--locked", "-p", package, "--features", "pulsehash-study",
                 "--lib", test,
                 "--", "--ignored", "--nocapture"],
                cwd=ROOT, env=env, stdout=subprocess.PIPE, text=True,
            )
            print(result.stdout, end="", flush=True)
            result.check_returncode()
            if result.stdout.count(marker) != 10:
                raise RuntimeError(f"{phase} did not verify all ten histories")
            if phase != "storage":
                if result.stdout.count(f"{marker} divisor=8 control=false precision=64") != 2:
                    raise RuntimeError(f"{phase} missing D=8 matrix Q64 histories")
            if phase == "restored":
                jobs = [line for line in result.stdout.splitlines()
                        if line.startswith("PASS recovered D8 jobs 17..32 ")]
                if len(jobs) != 2 or len(set(jobs)) != 2:
                    raise RuntimeError("expected both distinct D=8 recovered job sequences")
                late = [line for line in result.stdout.splitlines() if line.startswith("PASS late conflict ")]
                if len(late) != 5 or len(set(late)) != 5:
                    raise RuntimeError("expected five distinct late conflict profiles")
                switched = [line.removeprefix("PASS selected switch ") for line in result.stdout.splitlines()
                            if line.startswith("PASS selected switch ")]
                if len(switched) != 5 or set(switched) != {line.removeprefix("PASS late conflict ") for line in late}:
                    raise RuntimeError("selected branch switch profiles disagree with late conflicts")
            if phase == "storage":
                frames = [line for line in result.stdout.splitlines()
                          if line.startswith("PASS D8 hybrid frames ")]
                expected = [f"PASS D8 hybrid frames {i} slots 17..32 spends 17 and 32"
                            for i in (8, 9)]
                if sorted(frames) != expected:
                    raise RuntimeError("expected both D=8 hybrid frame histories exactly once")
                for index in range(10):
                    proof = f"PASS interrupted writer {index} before write and after sync"
                    if result.stdout.count(proof) != 1:
                        raise RuntimeError(f"missing or duplicate interruption proof for {index}")
        check_restored(work / "restored")
        print("PASS PulseHash RocksDB exchange")


if __name__ == "__main__":
    main()

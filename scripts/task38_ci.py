"""Select Task 38 software contracts for an exact candidate and check their results."""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
from pathlib import Path

MINER = "apps/pulsedag-miner/"
SRC = MINER + "src/"
CORE = "crates/pulsedag-core/"
MANIFEST = MINER + "Cargo.toml"
WORKSPACE = {"Cargo.lock", "Cargo.toml", CORE}
VECTORS = "fixtures/pow/v2_2_10_official_vectors.json"
DRIVER_TEST = {MINER + "tests/cuda_driver_launch_contract.rs", MINER + "tests/support/mock_cuda_driver.cpp"}
INFRA = {
    ".github/actions/task38-setup/action.yml",
    ".github/workflows/task38-gpu-contracts.yml",
    "scripts/task38_ci.py",
    "scripts/tests/test_task38_ci.py",
}


def source(*modules):
    return {SRC + module + ".rs" for module in modules}


# A trailing slash denotes the entire subtree. All other paths are exact.
PATHS = {
    "scheduler": source(
        "accelerator_scheduler", "bin/pulsedag-accelerator-scheduler-probe", "protocol_backend"
    ),
    "telemetry": source(
        "accelerator_scheduler", "accelerator_telemetry", "bin/pulsedag-accelerator-telemetry-probe"
    ),
    "opencl-discovery": source("lib", "main", "tests", "opencl_driver_launch"),
    "opencl-vectors": WORKSPACE | {MINER + "opencl/", VECTORS},
    "opencl-devices": source("lib", "opencl_backend"),
    "opencl-runtime": WORKSPACE
    | source("opencl_driver_launch")
    | {
        MANIFEST,
        MINER + "opencl/",
        MINER + "tests/opencl_driver_launch_contract.rs",
    },
    "opencl-wiring": WORKSPACE
    | source(
        "lib",
        "protocol_backend",
        "protocol_pow",
        "opencl_backend",
        "opencl_driver_launch",
    )
    | {MANIFEST, MINER + "opencl/", MINER + "tests/protocol_nonce_target_boundaries.rs"},
    "opencl-recovery": source("lib", "opencl_backend", "accelerator_scheduler"),
    "cuda-wiring": {MANIFEST}
    | source("main", "tests", "cuda_backend", "cuda_driver_launch", "protocol_backend", "protocol_pow"),
    "cuda-devices": source("main", "tests", "cuda_backend", "accelerator_scheduler", "protocol_backend"),
    "watchdog": DRIVER_TEST
    | source(
        "cuda_driver_launch",
        "opencl_driver_launch",
        "opencl_backend",
        "cuda_backend",
        "main",
        "tests",
        "heterogeneous_backend",
    )
    | {"docs/task38-cuda-watchdog-phase22-scope.md"},
    "cuda-recovery": source(
        "cuda_backend", "cuda_driver_launch", "accelerator_scheduler", "heterogeneous_backend"
    ),
    "partition": {MINER},
    "loopback": source("main", "tests", "accelerator_reconnect", "accelerator_scheduler") | {MANIFEST, "Cargo.lock"},
    "mixed": source(
        "main",
        "tests",
        "cuda_backend",
        "heterogeneous_backend",
        "lib",
        "opencl_backend",
        "accelerator_scheduler",
        "protocol_backend",
    ),
    "boundaries": source("protocol_pow", "protocol_backend")
    | {
        CORE + "src/pow.rs",
        CORE + "src/pow_v2.rs",
        CORE + "tests/pow_nonce_target_boundaries.rs",
        MINER + "tests/protocol_nonce_target_boundaries.rs",
    },
    "cuda-driver": DRIVER_TEST
    | source(
        "lib",
        "protocol_pow",
        "cuda_driver_launch",
        "cuda_runtime",
        "cuda_launch",
        "bin/cuda_probe",
    )
    | {
        MANIFEST,
        MINER + "cuda/kheavyhash.cu",
        MINER + "cuda/kheavyhash_launch.cu",
        MINER + "cuda/runtime_smoke.cu",
    },
    "cuda-vectors": {MINER + "cuda/", VECTORS, CORE + "tests/pow_v2_2_10_vectors.rs"},
    "cuda-search": source("protocol_backend", "protocol_pow")
    | {
        MINER + "tests/cuda_protocol_contract.rs",
        MINER + "cuda/kheavyhash.cu",
    },
    "cuda-runtime": {MANIFEST} | source("cuda_runtime", "bin/cuda_probe"),
    "probe": source(
        "bin/pulsedag_gpu_equivalence_probe",
        "opencl_driver_launch",
        "cuda_driver_launch",
        "cuda_runtime",
        "protocol_pow",
    )
    | {
        MANIFEST,
        "docs/task38-physical-gpu-equivalence-phase21-scope.md",
    },
    "reconnect-foundation": WORKSPACE
    | {MANIFEST}
    | source(
        "accelerator_scheduler",
        "accelerator_reconnect",
        "bin/pulsedag-accelerator-reconnect-probe",
        "bin/pulsedag-accelerator-scheduler-probe",
        "protocol_backend",
    ),
    "reconnect-runtime": WORKSPACE
    | {MANIFEST}
    | source(
        "main",
        "tests",
        "lib",
        "accelerator_reconnect",
        "accelerator_scheduler",
        "opencl_backend",
        "cuda_backend",
        "protocol_backend",
        "protocol_pow",
    ),
}

ANY_PR = {"partition", "loopback", "cuda-vectors"}
PR_ONLY = {"opencl-discovery", "opencl-devices", "opencl-recovery"}
PUSH_BRANCH = {
    "opencl-wiring": "codex/issue-1038-amd-opencl-wiring-phase11",
    "reconnect-foundation": "codex/issue-1038-reconnect-foundation-phase15",
}

# A scope may require several independent jobs. Each shared check runs once.
JOBS = {
    "accelerator-probes": {"scheduler", "telemetry"},
    "opencl-contracts": PR_ONLY | {"opencl-runtime", "opencl-wiring"},
    "amd-opencl-compile": {"opencl-vectors"},
    "canonical-opencl-source": {"opencl-runtime"},
    "canonical-vector-contract": {"opencl-vectors", "cuda-vectors"},
    "software-wiring-contract": {"cuda-wiring"},
    "cuda-workers": {"cuda-devices", "cuda-recovery"},
    "cuda-watchdog-software-contract": {"watchdog"},
    "cross-platform-watchdog-build": {"watchdog"},
    "task38-gpu-nonce-partition": {"partition"},
    "loopback-transport": {"loopback"},
    "mixed-vendor-contract": {"mixed"},
    "nonce-target-boundary-contract": {"boundaries"},
    "cuda-driver-launch-contract": {"cuda-driver"},
    "cuda-ptx-contracts": {"cuda-driver"},
    "cuda-runtime-contract": {"cuda-driver", "cuda-runtime"},
    "nvidia-cuda-compile": {"cuda-vectors", "cuda-search"},
    "canonical-protocol-search-contract": {"cuda-search"},
    "physical-equivalence-probe-software-contract": {"probe"},
    "reconnect-contracts": {"reconnect-foundation", "reconnect-runtime"},
}


def eligible(event, branch):
    if event == "pull_request" and branch:
        return set(PATHS) if branch == "main" else ANY_PR
    if event == "push" and branch in {"main", *PUSH_BRANCH.values()}:
        return {key for key in PATHS.keys() - PR_ONLY if PUSH_BRANCH.get(key, "main") == branch}
    raise ValueError(f"Unexpected event or branch {event!r} {branch!r}")


def select(event, branch, files):
    allowed = eligible(event, branch)
    # No reliable diff (e.g. new branch) means run every applicable contract.
    if not files or INFRA.intersection(files):
        return allowed
    return {
        scope
        for scope in allowed
        if any(
            path.startswith(rule) if rule.endswith("/") else path == rule
            for rule in PATHS[scope]
            for path in files
        )
    }


def changed_files(event, base, head):
    if (
        not re.fullmatch("[0-9a-f]{40}", head)
        or head != subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    ):
        raise ValueError("Unexpected candidate SHA")
    if not re.fullmatch("[0-9a-f]{40}", base) or base == "0" * 40:
        return None
    try:
        if event == "pull_request":
            bases = subprocess.check_output(
                ["git", "merge-base", "--all", base, head], text=True
            ).splitlines()
            if len(bases) != 1:
                return None
            base = bases[0]
        # Include both sides of renames. Never interpret filenames as shell input.
        raw = subprocess.check_output(["git", "diff", "--no-renames", "--name-only", "-z", base, head, "--"])
    except subprocess.CalledProcessError:
        return None
    return {os.fsdecode(path) for path in raw.split(b"\0") if path}


def plan(event, branch, files):
    scopes = select(event, branch, files)
    return {
        "scopes": sorted(scopes),
        "jobs": sorted(key for key, required in JOBS.items() if required & scopes),
    }


def verify(expected, needs):
    if needs["plan"]["result"] != "success":
        raise ValueError("GPU selection did not succeed")
    for key, value in expected.items():
        if json.loads(needs["plan"]["outputs"][key]) != value:
            raise ValueError(f"Unexpected selection for {key}")
    if set(needs) != {"plan", *JOBS}:
        raise ValueError("Missing or unexpected GPU job")
    for job in JOBS:
        wanted = "success" if job in expected["jobs"] else "skipped"
        if needs[job]["result"] != wanted:
            raise ValueError(f"{job} expected {wanted}, got {needs[job]['result']}")
    print(f"Verified {len(expected['jobs'])} GPU jobs for {expected['scopes']}")


def checked_test(command):
    """Fail on a nonzero exit or a successful Cargo invocation with zero passing tests."""
    if command[:2] != ["cargo", "test"]:
        raise ValueError("Expected cargo test")
    passed = 0
    with subprocess.Popen(
        command,
        stdout=subprocess.PIPE,
        text=True,
        errors="replace",
        env={**os.environ, "CARGO_TERM_COLOR": "never"},
    ) as process:
        for line in process.stdout:
            print(line, end="")
            result = re.match(r"^test result: ok\. (\d+) passed;", line)
            if result:
                passed += int(result[1])
        if process.wait():
            raise SystemExit(process.returncode)
    if not passed:
        raise SystemExit(f"No passing tests for {command!r}")


def main():
    mode = sys.argv[1]
    if mode == "check":
        checked_test(sys.argv[2:])
        return
    event = os.environ["GITHUB_EVENT_NAME"]
    files = changed_files(event, os.environ["BASE_SHA"], os.environ["CANDIDATE_SHA"])
    expected = plan(event, os.environ["TARGET_BRANCH"], files)
    if mode == "plan":
        print(expected)
        with Path(os.environ["GITHUB_OUTPUT"]).open("a", encoding="utf-8") as output:
            for key, value in expected.items():
                print(f"{key}={json.dumps(value)}", file=output)
    elif mode == "verify":
        verify(expected, json.loads(os.environ["NEEDS"]))
    else:
        raise ValueError(mode)


if __name__ == "__main__":
    main()

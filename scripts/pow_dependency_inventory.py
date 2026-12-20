"""List PoW migration references in one committed Git tree, including test controls."""
import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[1]
# Preserve the #1466 search verbatim for comparison with the indexed survey.
ORIGINAL = (
    "KHeavyHash|PreparedKHeavyHasher|canonical_pow_engine|canonical_pow_v2_adapter|"
    "verify_v3_header_pow|evaluate_v3_header_pow|canonical_pow_adapter|CanonicalPowEngine|"
    "build_protocol_pow_work|verify_backend_result_for_protocol|pow_accepts|pow_evaluate|"
    "pow_hash_hex|selected_pow_name|selected_pow_algorithm|pow_validation_result|"
    "mine_header_for_protocol|pow_preimage_bytes|ProtocolPowWork"
)
# Include dispatchers that never name the actual hashing algorithm.
DISPATCH = (
    "resolve_pow_identity_path|resolve_pow_validation_path|evaluate_pow_for_protocol|"
    "validate_pow_for_protocol|PowValidationPath|pow_native_kheavyhash|"
    "pow_hash_score_u64|verify_work|mine_header|pow_target_u64|pow_hash|"
    "validate_pow_header|canonical_pow|pow_v2|kheavy|heavy_hash"
)
# Identity and persistence consumers can depend on the migration without
# directly importing a proof engine. Keep these out of the legacy counts.
BINDING = (
    "PulseHash|BlockHeaderV3|ChainBindingV3|ProtocolActivationIdentity|"
    "genesis_v3|native_genesis|monetary_v3|retarget_v3|native_header_v3|"
    "native_envelope_v3|native_accepted|pre_nonce_template_v3|"
    "mining_template_v3|mining_submit_v3|pulsedag-miner|task38"
)
VERIFIER = re.compile(r"\bverify_v3_header_pow\s*\(")


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT)


def group(path):
    if path.startswith(".github/workflows/"):
        return "CI"
    if path.startswith(("docs/fixtures/", "fixtures/", "tools/", "fuzz/", "tests/")) or (
        "/tests/" in path or "/benches/" in path or path.endswith("/tests.rs")
        or "/pow_pulsehash_v1_fork_study" in path
    ):
        return "evidence"
    if path.startswith("docs/") or path.endswith(".md"):
        return "docs"
    if path.startswith("scripts/"):
        return "scripts"
    return path.split("/")[1] if path.startswith(("crates/", "apps/")) else "other"


def scan(revision):
    commit = git("rev-parse", "--verify", "--end-of-options", revision + "^{commit}").decode().strip()
    tree = git("rev-parse", commit + "^{tree}").decode().strip()
    paths = git("ls-tree", "-r", "--name-only", "-z", commit).split(b"\0")[:-1]
    result = {"commit": commit, "tree": tree, "tracked_paths": len(paths)}
    files = {}
    calls = []
    for key, pattern in (("literal", "KHeavyHash"), ("original", ORIGINAL),
                         ("extended", ORIGINAL + "|" + DISPATCH), ("binding", BINDING)):
        matches = {}
        # NUL delimiters keep punctuation in a path separate from line numbers.
        output = subprocess.run(
            ["git", "grep", "--no-color", "--no-column", "-z", "-nIiE", pattern, commit, "--"],
            cwd=ROOT, stdout=subprocess.PIPE, check=False,
        )
        if output.returncode not in (0, 1):
            output.check_returncode()
        for row in output.stdout.split(b"\n"):
            if not row:
                continue
            ref, number, line = row.split(b"\0", 2)
            path = ref.decode().removeprefix(commit + ":")
            matches.setdefault(path, []).append(int(number))
            if (key == "extended" and path.startswith(("crates/", "apps/"))
                    and "/src/" in path and path.endswith(".rs")
                    and path != "crates/pulsedag-core/src/pow_v3.rs"
                    and VERIFIER.search(line.decode(errors="replace"))):
                calls.append(f"{path}:{int(number)}")
        for path, lines in matches.items():
            files.setdefault(path, {"area": group(path)})[key] = lines
        result[key] = {"files": len(matches), "lines": sum(map(len, matches.values())),
                       "by_area": dict(Counter(map(group, matches)))}
    result["matched_paths"] = len(files)
    result["native_call_lines"] = sorted(calls)
    encoded = json.dumps(files, sort_keys=True, separators=(",", ":")).encode()
    result["locations_sha256"] = hashlib.sha256(encoded).hexdigest()
    return result, files


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("revision", help="local commit, tag or branch")
    parser.add_argument("--locations", action="store_true", help="include all file and line numbers")
    args = parser.parse_args()
    summary, locations = scan(args.revision)
    if args.locations:
        summary["locations"] = locations
    print(json.dumps(summary, indent=2, sort_keys=True))

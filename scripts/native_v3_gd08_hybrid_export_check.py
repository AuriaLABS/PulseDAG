#!/usr/bin/env python3
"""Check a Rust-exported hybrid GD-08 corpus against the independent oracle.

Verifies the provenance fields and the input hash, that the corpus has the
shape #1702 requires, that the accounting oracle reproduces the Rust results
for both hypotheses, and that mutating a root, a fee or the block order is
detected. Python standard library only. Dormant test evidence, NOT consensus.
"""
import argparse
import copy
import hashlib
import importlib.util
import json
from pathlib import Path

ORACLE = Path(__file__).with_name("native_v3_gd08_utxo_accounting_oracle.py")
PROVENANCE = {
    "source_sha", "fixture_version", "chain_id", "genesis_hash", "genesis_timestamp_ns",
    "pow_identity", "authorization", "trial_k", "order_digest", "hypotheses",
    "opening_precondition", "input_sha256", "status",
}


def require(condition, reason):
    if not condition:
        raise SystemExit(f"FAIL: {reason}")


def load_oracle():
    spec = importlib.util.spec_from_file_location("gd08_oracle", ORACLE)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def input_sha256(export):
    data = {"opening": export["opening"], "blocks": export["blocks"]}
    return hashlib.sha256(json.dumps(data, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def mismatches(oracle, export):
    try:
        return oracle.evaluate(export) != export["expected"]
    except ValueError:
        return True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("export", type=Path)
    parser.add_argument("--source-sha", required=True)
    args = parser.parse_args()
    export = json.loads(args.export.read_text(encoding="utf-8"))
    oracle = load_oracle()

    provenance = export["provenance"]
    require(set(provenance) == PROVENANCE, "unexpected provenance fields")
    require(provenance["source_sha"] == args.source_sha, "export is not from the exact head")
    require("PROVISIONAL" in provenance["pow_identity"] and "#1628" in provenance["pow_identity"],
            "PoW identity must stay marked provisional")
    require("ML-DSA-65" in provenance["authorization"]
            and "no classical fallback" in provenance["authorization"], "authorization identity")
    require(provenance["hypotheses"] == ["all_envelopes", "eligible_only"], "hypotheses")
    require(provenance["input_sha256"] == input_sha256(export), "input hash mismatch")

    roles = [block["role"] for block in export["blocks"]]
    require({"Selected", "MergeBlue", "MergeRed"} <= set(roles), "missing GD-08 roles")
    expected = export["expected"]
    reasons = {reason for result in expected.values() for _, reason in result["skipped"]}
    require(reasons == {"red-policy", "unavailable-input"}, "missing conflict or policy exclusion")
    require(all(fee > 0 for block in export["blocks"] for fee in
                [tx["fee"] for tx in block["txs"]]), "every ordinary spend carries a fee")
    require(expected["all_envelopes"]["state_root"] != expected["eligible_only"]["state_root"],
            "hypotheses must be distinguishable")

    require(oracle.evaluate(export) == expected, "oracle does not reproduce the Rust export")

    mutations = {}
    wrong_root = copy.deepcopy(export)
    wrong_root["expected"]["all_envelopes"]["state_root"] = "00" * 32
    mutations["root"] = wrong_root
    wrong_fee = copy.deepcopy(export)
    block_id, fee = wrong_fee["expected"]["eligible_only"]["fees_by_block"][-1]
    wrong_fee["expected"]["eligible_only"]["fees_by_block"][-1] = [block_id, fee + 1]
    mutations["fee"] = wrong_fee
    # Swapping the two merged non-red siblings reverses the conflict winner.
    wrong_order = copy.deepcopy(export)
    blocks = wrong_order["blocks"]
    i, j = [n for n, block in enumerate(blocks) if block["role"] in ("Selected", "MergeBlue")
            and block["height"] == blocks[-1]["height"] - 1]
    blocks[i], blocks[j] = blocks[j], blocks[i]
    mutations["order"] = wrong_order
    for name, mutated in mutations.items():
        require(mismatches(oracle, mutated), f"{name} mutation was not detected")

    print(f"PASS: hybrid GD-08 export at {args.source_sha}: provenance, input hash "
          f"{provenance['input_sha256']}, {len(export['blocks'])} ordered blocks, both "
          "hypotheses reproduced; root/fee/order mutations detected")


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Check independent matrix-free diagnostic pins; never a consensus implementation."""
import json
from pathlib import Path
from pulsehash_v1_1_oracle import turboshake256

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "docs" / "fixtures"

def check():
    controls = json.loads((FIXTURES / "pulsehash_matrix_controls_vectors.json").read_text())
    source = json.loads((FIXTURES / "pulsehash_v1_1_vectors.json").read_text())
    expected = {v["name"]: v for v in source["vectors"]}
    rows = controls["vectors"]
    if len(rows) != len(expected) or {r["name"] for r in rows} != set(expected):
        raise ValueError("fixture coverage mismatch")
    for row in rows:
        old = expected[row["name"]]
        for key in ("chain_id", "pre_pow_hex", "nonce"):
            if row[key] != old[key]:
                raise ValueError(f"{row['name']}: source {key} mismatch")
        if row["matrix_digest"] != old["digest"]:
            raise ValueError(f"{row['name']}: matrix reference changed")
        pre = bytes.fromhex(row["pre_pow_hex"])
        nonce = int(row["nonce"]).to_bytes(8, "little")
        p = turboshake256(0x11, pre, 32)
        a = turboshake256(0x12, p + nonce, 32)
        b = turboshake256(0x13, a, 32)
        for key, got in (("prehash", p), ("nonce_stage", a), ("two_stage", b)):
            if got.hex() != row[key]:
                raise ValueError(f"{row['name']}: {key} mismatch")
        print(f"PASS {row['name']} matrix-free controls")
    # These are RAW preimage controls: equal preimages and nonces must have
    # equal outputs regardless of the fixture's separate chain_id label.
    by_name = {r["name"]: r for r in rows}
    if by_name["chain-id-prefix-a"]["two_stage"] != by_name["chain-id-prefix-ab"]["two_stage"]:
        raise ValueError("raw preimage control unexpectedly binds metadata")
    print(f"PASS {len(rows)} matrix-free control vectors")

if __name__ == "__main__":
    check()

#!/usr/bin/env python3
"""Independent framing pins for the dormant pre-genesis identity study."""
import hashlib
import json
import struct
from pathlib import Path
from unittest.mock import patch

import pulsehash_v1_1_oracle as oracle
from native_v3_header_hash_oracle import canonical_material as canonical_header

FIXTURES = Path(__file__).resolve().parents[1] / "docs" / "fixtures"
PROFILE = FIXTURES / "pulsehash_v1_1_study_spec.txt"
VECTORS = FIXTURES / "pulsehash_v1_1_identity_vectors.json"
INTERVAL_NS = 500_000_000
TIME_NS = 1_800_000_000_000_000_001
CONFIG = b"PulseDAG/PulseHash/config-study/v1"

DOMAIN = b"PulseDAG/PulseHash/pre-genesis-study/v1"

def lp(value):
    return struct.pack("<I", len(value)) + value

def commitment(network, algorithm, config, recipe):
    label = oracle.study_id(network)
    if any(type(x) is not bytes or len(x) != 32 for x in (algorithm, config)):
        raise ValueError("invalid digest width")
    if type(recipe) is not bytes or not 1 <= len(recipe) <= 8192:
        raise ValueError("invalid recipe")
    return hashlib.sha256(lp(DOMAIN) + lp(label) + algorithm + config + lp(recipe)).hexdigest()


def config_bytes(trial_k):
    # Closed, fixed-order binary schema. K is a study input only.
    if type(trial_k) is not int or not 0 <= trial_k <= 128:
        raise ValueError("K outside trial budget")
    return CONFIG + struct.pack("<IIIQIQI", 3, oracle.MIN_TARGET_BITS, oracle.POW_LIMIT_BITS,
                                INTERVAL_NS, 20, 2 * INTERVAL_NS, trial_k)


def genesis(time_ns):
    return dict(version=3, parents=[], timestamp_ns=time_ns, difficulty=oracle.POW_LIMIT_BITS,
                nonce=0, merkle_root=hashlib.sha256(b"PulseDAG:merkle-empty:v1").hexdigest(),
                state_root=hashlib.sha256(lp(b"PulseDAG:utxo-state-root:v1") + bytes(8)).hexdigest(),
                blue_score=0, height=0)


def identity(label, trial_k, time_ns, spec):
    header = genesis(time_ns)
    recipe = canonical_header(header, label, True)
    cfg = config_bytes(trial_k)
    config_hash = hashlib.sha256(cfg).digest()
    chain = commitment(label, spec, config_hash, recipe)
    block = hashlib.sha256(canonical_header(header, chain, True)).hexdigest()
    return dict(label=label, trial_k=trial_k, time_ns=str(time_ns), config_hex=cfg.hex(),
                config_sha256=config_hash.hex(), chain=chain, genesis=block)


def study_vectors():
    spec = hashlib.sha256(PROFILE.read_bytes().replace(b"\r\n", b"\n")).digest()
    rows = [identity(label, k, time, spec) for label, k, time in [
        ("study-testnet", 3, TIME_NS), ("study-mainnet", 3, TIME_NS),
        ("study-testnet", 4, TIME_NS), ("study-testnet", 3, TIME_NS + 1)]]
    for key in ("chain", "genesis"):
        if len(set(r[key] for r in rows)) != len(rows):
            raise ValueError("identity mutation did not change " + key)
    local = rows[0]
    matrix = oracle.chain_matrix(local["chain"])
    children = []
    # Header-only probes. A valid digest must never override ancestry or expected bits.
    for name, parent, bits in [
            ("local", local["genesis"], oracle.POW_LIMIT_BITS),
            ("foreign-parent", rows[1]["genesis"], oracle.POW_LIMIT_BITS),
            ("wrong-bits", local["genesis"], 0x1f7fffff)]:
        header = dict(genesis(TIME_NS + INTERVAL_NS), height=1, blue_score=1,
                      parents=[parent], difficulty=bits)
        pre = canonical_header(header, local["chain"], False)
        target = oracle.target_from_bits(bits)
        for nonce in range(1 << 16):
            digest = oracle.digest(matrix, pre, nonce)
            if oracle.meets_target(digest, target):
                header["nonce"] = nonce
                children.append(dict(name=name, header=header, digest=digest.hex()))
                break
        else:
            raise ValueError("no synthetic nonce within search budget")
    return dict(spec_sha256=spec.hex(), identities=rows, children=children)


def rejects(fn, *args):
    try:
        fn(*args)
    except ValueError:
        return
    raise ValueError(f"{fn.__name__} accepted malformed input")


def boundaries():
    for label in ("a", "Z9-_.:", "a" * 64):
        oracle.chain_matrix(label)
        commitment(label, bytes(32), bytes(32), bytes(8192))
    for label in ("", "a" * 65, "a b", "a\0", "é", "a/b", "a\n", "a\x7f", "!"):
        rejects(oracle.chain_matrix, label)
        rejects(commitment, label, bytes(32), bytes(32), b"x")
    for size in (0, 8193):
        rejects(commitment, "a", bytes(32), bytes(32), bytes(size))
    for size in (31, 33):
        rejects(commitment, "a", bytes(size), bytes(32), b"x")
        rejects(commitment, "a", bytes(32), bytes(size), b"x")
    for k in (-1, 129, True):
        rejects(config_bytes, k)
    with patch.object(oracle, "rank_mod_p", side_effect=[63] * 16) as rank:
        rejects(oracle.chain_matrix, "a")
        if rank.call_count != 16:
            raise ValueError("retry exhaustion mismatch")
    with patch.object(oracle, "rank_mod_p", side_effect=[63] * 15 + [64]) as rank:
        last = oracle.chain_matrix("a")
        if rank.call_count != 16 or last == rank.call_args_list[0].args[0]:
            raise ValueError("last draw or stream continuation mismatch")
    print("PASS identifier, digest, recipe, K and 16-draw boundaries")


def main():
    recipe = b"synthetic-genesis-recipe"
    rows = [
        ("study-testnet", 17, 34, recipe, "b025a9b39a84657d6cc100493c96cd677955b52d11e8eb606a9740a8610228a0"),
        ("study-mainnet", 17, 34, recipe, "dc9ea6a1f1481a4c0305759340de4e6843d5fdb45440d0671d46a2020a9b5c4e"),
        ("study-testnet", 18, 34, recipe, "92a5c43ad932e59933fdaf42f03561d070077d57e36b68029f32cab10ba4043c"),
        ("study-testnet", 17, 35, recipe, "bba206d903f035f919dbb86de317d734e43be4f13d958c2228c5ebd2d448d2a9"),
        ("study-testnet", 17, 34, recipe + b"!", "8bf540a044923c753d09dbab8e8f64fd5e8cf6dfe5d7d80acc527766ad9d38d0"),
    ]
    for network, algorithm, config, data, expected in rows:
        if commitment(network, bytes([algorithm]) * 32, bytes([config]) * 32, data) != expected:
            raise ValueError("identity framing mismatch")
    print("PASS 5 synthetic pre-genesis commitment pins")

    boundaries()
    if study_vectors() != json.loads(VECTORS.read_text(encoding="utf-8")):
        raise ValueError("identity or first-child fixture mismatch")
    print("PASS 4 real-format genesis identities and 3 first-child work probes")


if __name__ == "__main__":
    main()

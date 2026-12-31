#!/usr/bin/env python3
"""Independent vectors of the proposed D=8 rule that counts blue blocks.

Written from docs/fixtures/pulsehash_v1_1_work_profile_d8_blue.txt, without the Rust code.
The rule is a proposal: no identity uses it. See docs/GD08_BLOCK_RATE.md.

  pulsehash_d8_blue.py --generate OUT.json
  pulsehash_d8_blue.py --self-test docs/fixtures/pulsehash_v1_1_blue_retarget_d8.json
"""
import argparse
import hashlib
import json
import random
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))
import pulsehash_boundary_d8_q64 as d8  # noqa: E402

RULES = ROOT / "docs/fixtures/pulsehash_v1_1_work_profile_d8_blue.txt"


def blue(window):
    """window: [(timestamp_ns, bits, blue_score)], newest first."""
    if any(a[2] <= b[2] for a, b in zip(window, window[1:])):
        raise ValueError("scores must strictly decrease")
    if len(window) == 1:
        mean = d8.TICK_NS
    else:
        mean = (window[0][0] - window[-1][0]) // (window[0][2] - window[-1][2])
    # Two samples with this mean between them get the same answer from the pinned rule. A
    # mean below one nanosecond saturates like one.
    result = d8.d8([(window[0][0], window[0][1]), (window[0][0] - max(mean, 1), window[0][1])])
    return dict(mean_ns=mean, multiplier_bps=result["multiplier_bps"], next_bits=result["next_bits"])


def make(bits, gaps, blues, start=1_800_000_000_123_456_789, score=1_000_000):
    """gaps and blues: time and score between neighbors, newest first."""
    out = [(start, bits, score)]
    for gap, gained in zip(gaps, blues, strict=True):
        start, score = start - gap, score - gained
        out.append((start, bits, score))
    return out


def rows():
    base, tick = 0x1D00FFFF, d8.TICK_NS
    cases = [
        ("single-sample", make(base, [], [])),
        ("no-merges-on-target", make(base, [tick] * 19, [1] * 19)),
        ("two-blue-per-tick-hardens", make(base, [tick] * 19, [2] * 19)),
        ("parallel-on-target", make(base, [2 * tick] * 19, [2] * 19)),
        ("selected-chain-slow-but-dag-on-target", make(base, [5 * tick] * 19, [5] * 19)),
        ("one-wide-merge-33", make(base, [tick] * 19, [33] + [1] * 18)),
        ("remainder-rounds-down", make(base, [tick * 3 + 1] + [tick * 3] * 18, [3] * 19)),
        ("short-window", make(base, [900_000_000, 100_000_000], [4, 1])),
        ("mean-below-one-ns", make(base, [1] * 19, [257] * 19)),
        ("very-slow", make(base, [10**13] * 19, [2] * 19)),
        ("easiest-target-stays", make(d8.oracle.POW_LIMIT_BITS, [9 * tick] * 19, [2] * 19)),
        ("hardest-target-stays", make(d8.oracle.MIN_TARGET_BITS, [tick] * 19, [9] * 19)),
    ]
    rng = random.Random(20261231)
    for number in range(40):
        size = rng.randrange(1, 20)
        blues = [rng.choice([1, 1, 2, 3, rng.randrange(1, 258)]) for _ in range(size)]
        gaps = [rng.randrange(1, 3 * tick * gained) for gained in blues]
        bits = rng.choice([base, 0x1F7FFFFF, 0x200FFFFF, 0x1C123456])
        cases.append((f"random-{number}", make(bits, gaps, blues)))
    return [
        dict(
            name=name,
            samples=[
                dict(timestamp_ns=str(t), bits=f"{b:#010x}", blue_score=s) for t, b, s in window
            ],
            **blue(window),
        )
        for name, window in cases
    ]


def build():
    text = RULES.read_bytes().replace(b"\r\n", b"\n")
    return dict(
        kind="proposed D=8 retarget over blue score, not in use",
        generator="scripts/pulsehash_d8_blue.py --generate",
        work_rules_sha256=hashlib.sha256(text).hexdigest(),
        rows=rows(),
    )


def main():
    parser = argparse.ArgumentParser()
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--generate", type=Path)
    group.add_argument("--self-test", type=Path)
    args = parser.parse_args()
    if args.generate:
        args.generate.write_text(json.dumps(build(), indent=1) + "\n", encoding="utf-8")
    elif json.loads(args.self_test.read_text(encoding="utf-8")) != build():
        raise SystemExit("vectors differ")
    print("PASS proposed D=8 blue retarget: 52 windows")


if __name__ == "__main__":
    main()

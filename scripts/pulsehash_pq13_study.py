#!/usr/bin/env python3
"""PQ-13 research only. No live chain state, hardware claims or mining code."""
import json
import math
from pathlib import Path

from pulsehash_v1_1_oracle import (
    MIN_TARGET_BITS, POW_LIMIT_BITS, bits_from_target, bits_valid, chain_matrix, target_from_bits, turboshake256,
)

SPACE = 1 << 256
NONCES = 1 << 64
BASE = 0x1D00FFFF
TICK_NS = 500_000_000
FIXTURE = Path(__file__).resolve().parents[1] / "docs/fixtures/pulsehash_v1_1_retarget.json"


def target(bits):
    if type(bits) is not int or not 0 <= bits < 1 << 32 or not bits_valid(bits):
        raise ValueError("noncanonical or out-of-range target")
    return int.from_bytes(target_from_bits(bits), "big")


def work(bits):
    return SPACE // (target(bits) + 1)


def retarget(bits, interval_ns):
    """Fixed-spacing, 20-sample study window. Rust signed division truncates toward zero."""
    old = target(bits)
    if type(interval_ns) is not int or not 0 < interval_ns <= ((1 << 64) - 2) // 19:
        raise ValueError("invalid study interval")
    raw = TICK_NS * 10_000 // interval_ns
    delta = raw - 10_000
    damped = (1 if delta >= 0 else -1) * (abs(delta) // 2)
    multiplier = 10_000 if abs(delta) <= 800 else max(8000, min(12500, 10_000 + damped))
    reciprocal = (100_000_000 + multiplier // 2) // multiplier
    scaled, remainder = divmod(old * reciprocal, 10_000)
    if reciprocal > 10_000 and remainder:
        scaled += 1
    bounded = max(target(MIN_TARGET_BITS), min(target(POW_LIMIT_BITS), scaled))
    new_bits = bits_from_target(bounded.to_bytes(32, "big"))
    return dict(bits=bits, interval_ns=interval_ns, multiplier_bps=multiplier,
                next_bits=new_bits, work_before=str(work(bits)), work_after=str(work(new_bits)))


def windows():
    rows = [retarget(BASE, ns) for ns in (
        250_000_000, 400_000_000, 462_910_000, 463_000_000, TICK_NS,
        543_470_000, 543_480_000, 600_000_000, 1_000_000_000)]
    rows += [retarget(b, ns) for b in (MIN_TARGET_BITS, POW_LIMIT_BITS)
             for ns in (250_000_000, 1_000_000_000)]
    return rows


def search(bits):
    # Independent random-function heuristic, not an assertion about a concrete header.
    p = (target(bits) + 1) / SPACE
    any_solution = -math.expm1(NONCES * math.log1p(-p))
    expected = NONCES * p
    # Fixed-density proxy only where many marked nonces are expected.
    peak = None
    if expected >= 10000 and p < 0.1:
        peak = round(math.pi / (4 * math.asin(math.sqrt(p))) - 0.5)
    return p, expected, any_solution, peak


def grover(marked, n, iterations):
    if not 0 <= marked <= n or n <= 0 or iterations < 0:
        raise ValueError("invalid search parameters")
    angle = math.asin(math.sqrt(marked / n))
    return math.sin((2 * iterations + 1) * angle) ** 2


def check_matrix_pair():
    # Fixed intermediate S inputs from #1631. No header or nonce preimages are known.
    matrix = chain_matrix("pulsedag-v3-pulsehash-test")
    expected = "b17b16e47f1caa653d24a023ac0d05c620486966d93c904d80f6314632156b7d"
    for stage in ("925835d64d2e99460f0793108f3f36f5126b4b55fb1fa26ea3d403650037484e",
                  "925834d64d2e99460f0793108f3f36f5126b4b55fb1fa26ea3d403650037484e"):
        nibbles = [int(c, 16) for c in stage]
        quantized = [sum(a*b for a, b in zip(row, nibbles)) // 1024 for row in matrix]
        mask = int("".join(format(v, "x") for v in quantized), 16)
        if int(stage, 16) ^ mask != int(expected, 16):
            raise ValueError("matrix intermediate pin mismatch")
    final = turboshake256(0x13, bytes.fromhex(expected), 32).hex()
    if final != "2dfc611cf8166a2af86336d7f06b22ca45e8ce08ab22858a2ef4522399a2ced8":
        raise ValueError("final stage mismatch")
    print("PASS #1631 fixed inner pair on arbitrary S inputs only")


def check():
    check_matrix_pair()
    if windows() != json.loads(FIXTURE.read_text(encoding="utf-8")):
        raise ValueError("retarget vector mismatch")
    pins = {POW_LIMIT_BITS: 2, 0x1F7FFFFF: 512, 0x1E7FFFFF: 131072,
            BASE: 4295032833, MIN_TARGET_BITS: 1 << 255}
    if {b: work(b) for b in pins} != pins:
        raise ValueError("exact work mismatch")
    if grover(0, 4, 1) != 0 or not math.isclose(grover(1, 4, 1), 1):
        raise ValueError("small-domain search check failed")
    if not math.isclose(search(0x19010000)[2], 1 - math.exp(-1)):
        raise ValueError("finite nonce-space check failed")
    if not math.isclose(search(MIN_TARGET_BITS)[2], 2 ** -191, rel_tol=1e-13, abs_tol=0):
        raise ValueError("sparse target check failed")
    for value in (0, 1, 0x2100FFFF, 0x20800000, -1, 1 << 32, True):
        try:
            target(value)
        except ValueError:
            continue
        raise ValueError("invalid bits accepted")
    print("PASS 13 windows, 5 exact work pins, malformed bits, small and sparse search checks")


def main():
    check()
    print("bits         p          mean_hits     Pr(any)     density_peak_iterations")
    for bits in (POW_LIMIT_BITS, 0x1F7FFFFF, BASE, 0x1B00FFFF, 0x19010000, MIN_TARGET_BITS):
        p, mean, any_hit, peak = search(bits)
        print(f"{bits:#010x} {p:.7g} {mean:.7g} {any_hit:.7g} {peak}")
    p, mean, _, peak = search(BASE)
    for ms in (5, 50, 500):
        print(f"{ms} ms: {peak * 1000 / ms:.0f} complete iterations/s to reach density peak")
    # Explicitly hypothetical, one measurement on each independent template.
    for j in (50, 500, 5000):
        q = grover(round(mean), NONCES, j)
        classical = -math.expm1(j * math.log1p(-p))
        print(f"j={j} q={q:.7g} classical={classical:.7g} q4={1-(1-q)**4:.7g} "
              f"break_even_cost_ratio={q / (j * p):.7g}")
    for row in windows():
        print(f"{row['bits']:#010x} {row['interval_ns']} ns -> {row['next_bits']:#010x}, "
              f"{row['multiplier_bps']} bps, work {row['work_after']}")


if __name__ == "__main__":
    main()

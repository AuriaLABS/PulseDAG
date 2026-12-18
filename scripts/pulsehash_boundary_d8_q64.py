#!/usr/bin/env python3
"""POW-01 (#1628) independent reference: acceptance boundary, Q64 work and D=8 retarget.

Research evidence only. No chain state, activation or production identity.

Three separate families, kept apart on purpose:

* ``comparison``: the digest-vs-target function alone, at T-1, T and T+1 for
  canonical compact targets (interior ones, plus the two edges labelled as such).
  Real headers cannot place a digest on T exactly (probability ~2^-256 per try),
  so this family uses synthetic 32-byte digests.
* ``headers``: real v3 headers hashed with PulseHash v1.1 at one interior target.
  The scan keeps the accepted nonce closest below T and the rejected nonce
  closest above T, and records both margins. It proves the header path applies
  the same comparison; it does not reach T exactly.
* ``work_q64`` and ``retarget_d8``: integer work floor(2^(256+p)/(T+1)) for p in
  {0, 64}, and the D=8 rule of docs/fixtures/pulsehash_v1_1_work_profile_d8.txt,
  written here from that text with Python integers and Fractions (no Rust port).

Target/compact conversion and the digest come from scripts/pulsehash_v1_1_oracle.py.

Usage:
  pulsehash_boundary_d8_q64.py --generate OUT.json
  pulsehash_boundary_d8_q64.py --self-test docs/fixtures/pulsehash_v1_1_boundary_d8_q64.json
"""
import argparse
import json
import sys
from fractions import Fraction
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import pulsehash_v1_1_oracle as oracle  # noqa: E402

SPACE = 1 << 256
TICK_NS = 500_000_000
WINDOW = 20
DIVISOR = 8
CHAIN = "pulsedag-testnet-v3"
MIN_T = int.from_bytes(oracle.target_from_bits(oracle.MIN_TARGET_BITS), "big")
LIMIT_T = int.from_bytes(oracle.target_from_bits(oracle.POW_LIMIT_BITS), "big")


def target(bits):
    if not oracle.bits_valid(bits):
        raise ValueError(f"noncanonical or out-of-range bits {bits:#010x}")
    return int.from_bytes(oracle.target_from_bits(bits), "big")


def h32(value):
    if not 0 <= value < SPACE:
        raise ValueError("value outside 256 bits")
    return f"{value:064x}"


# ---- comparison function -------------------------------------------------

INTERIOR_BITS = [0x02010100, 0x1D00FFFF, 0x1F7FFFFF, 0x200FFFFF, 0x207FFFFE]
EDGE_BITS = [oracle.MIN_TARGET_BITS, oracle.POW_LIMIT_BITS]


def comparison_rows():
    rows = []
    for kind, group in (("interior", INTERIOR_BITS), ("edge", EDGE_BITS)):
        for bits in group:
            t = target(bits)
            if kind == "interior" and not MIN_T < t < LIMIT_T:
                raise ValueError(f"{bits:#010x} is not interior")
            for offset in (-1, 0, 1):
                d = t + offset
                accepted = oracle.meets_target(d.to_bytes(32, "big"), t.to_bytes(32, "big"))
                if accepted != (offset <= 0):
                    raise ValueError("oracle comparison disagrees with <=")
                rows.append(dict(kind=kind, bits=f"{bits:#010x}", target=h32(t),
                                 offset=offset, digest=h32(d), accepted=accepted))
    return rows


# ---- real headers --------------------------------------------------------

HEADER_BITS = 0x200FFFFF  # interior, p(accept) ~ 1/16
SCAN = 2048


def header_rows():
    enc = oracle._header_encoder()
    matrix = oracle.chain_matrix(CHAIN)
    base = dict(version=3, parents=["1" * 64, "4" * 64], timestamp_ns=1800000000000000000,
                difficulty=HEADER_BITS, nonce=0, merkle_root="2" * 64, state_root="3" * 64,
                blue_score=12, height=5)
    t = target(HEADER_BITS)
    pre = enc.canonical_material(base, CHAIN, include_nonce=False)
    below = above = None
    accepted_count = 0
    for nonce in range(SCAN):
        d = int.from_bytes(oracle.digest(matrix, pre, nonce), "big")
        if d <= t:
            accepted_count += 1
            if below is None or d > below[1]:
                below = (nonce, d)
        elif above is None or d < above[1]:
            above = (nonce, d)
    rows = []
    for name, (nonce, d), accepted in (("closest-accepted", below, True),
                                       ("closest-rejected", above, False)):
        rows.append(dict(name=name, chain_id=CHAIN, header=dict(base, nonce=nonce),
                         target=h32(t), pre_pow_hex=pre.hex(), digest=h32(d), accepted=accepted,
                         margin=str(t - d) if accepted else str(d - t)))
    return rows, dict(scanned=SCAN, accepted=accepted_count)


# ---- Q64 work ------------------------------------------------------------

WORK_BITS = [oracle.MIN_TARGET_BITS, 0x02010100, 0x1D00FFFF, 0x1F7FFFFF,
             0x200FFFFF, 0x207FFFFE, oracle.POW_LIMIT_BITS]


def credit(bits, precision):
    """floor(2^(256+p)/(T+1)) via an exact Fraction, then floor."""
    value = Fraction(1 << (256 + precision), target(bits) + 1)
    return value.numerator // value.denominator


def work_rows():
    rows = []
    total = 0
    for bits in WORK_BITS:
        q0, q64 = credit(bits, 0), credit(bits, 64)
        if q64 >> 64 != q0 or q64 >= 1 << 512:
            raise ValueError("precision relation violated")
        total += q64
        rows.append(dict(bits=f"{bits:#010x}", work_q0=str(q0), work_q64=str(q64),
                         q64_fraction_hex=f"{q64 & ((1 << 64) - 1):016x}"))
    adjacent = [dict(bits=f"{b:#010x}", work_q0=str(credit(b, 0)), work_q64=str(credit(b, 64)))
                for b in (oracle.POW_LIMIT_BITS, oracle.POW_LIMIT_BITS - 1)]
    return rows, str(total), adjacent


# ---- D=8 retarget --------------------------------------------------------

def trunc_div(a, b):
    q = abs(a) // abs(b)
    return q if (a >= 0) == (b > 0) else -q


def round_half_up(fraction):
    return (fraction + Fraction(1, 2)).__floor__()


def d8(newest_first):
    """Work profile D=8 text, line by line. newest_first: [(timestamp_ns, bits)]."""
    if not 1 <= len(newest_first) <= WINDOW:
        raise ValueError("window size")
    times = [t for t, _ in newest_first]
    if any(a <= b for a, b in zip(times, times[1:])) or min(times) <= 0:
        raise ValueError("timestamps must strictly decrease")
    intervals = len(times) - 1
    mean = (times[0] - times[-1]) // intervals if intervals else TICK_NS  # rounds down
    ratio = Fraction(TICK_NS * 10_000, mean).__floor__()
    if 9200 <= ratio <= 10800:
        multiplier = 10_000
    else:
        multiplier = max(8000, min(12500, 10_000 + trunc_div(ratio - 10_000, DIVISOR)))
    reciprocal = round_half_up(Fraction(100_000_000, multiplier))
    current = min(max(target(newest_first[0][1]), MIN_T), LIMIT_T)
    exact = Fraction(current * reciprocal, 10_000)
    easing = reciprocal > 10_000
    scaled = -((-exact.numerator) // exact.denominator) if easing else exact.numerator // exact.denominator
    bounded = min(max(scaled, MIN_T), LIMIT_T)
    bits = oracle.bits_from_target(bounded.to_bytes(32, "big"))
    return dict(mean_ns=mean, ratio=ratio, multiplier_bps=multiplier, reciprocal=reciprocal,
                easing=easing, scaled_target=h32(scaled), rounding_changed=exact.denominator != 1,
                bounded_target=h32(bounded), next_bits=f"{bits:#010x}")


def mean_for_ratio(r):
    """Largest integer mean whose ratio floor(5e12/mean) equals r."""
    mean = TICK_NS * 10_000 // r
    assert Fraction(TICK_NS * 10_000, mean).__floor__() == r
    return mean


def window(bits, mean, remainder=0, samples=WINDOW, start=1_800_000_000_000_000_000):
    """Newest-first window; the first interval carries `remainder` extra ns so the mean floors."""
    assert 0 <= remainder < samples - 1 or samples == 1
    t, out = start, []
    for i in range(samples):
        out.append((t, bits))
        t -= mean + (remainder if i == 0 else 0)
    return out


def retarget_rows():
    base = 0x1D00FFFF
    cases = [
        ("deadband-upper-edge-10800", base, mean_for_ratio(10800), 0),
        ("deadband-upper-out-10801", base, mean_for_ratio(10801), 0),
        ("deadband-lower-edge-9200", base, mean_for_ratio(9200), 0),
        ("deadband-lower-out-9199-trunc-not-floor", base, mean_for_ratio(9199), 0),
        ("negative-807-truncates-to-100", base, mean_for_ratio(9193), 0),
        ("negative-808-exact-101", base, mean_for_ratio(9192), 0),
        ("positive-807-truncates-to-100", base, mean_for_ratio(10807), 0),
        ("positive-808-exact-101", base, mean_for_ratio(10808), 0),
        # total = 19*mean + 18: floor keeps ratio 10801 (adjust); a ceiling would give 10800 (deadband).
        ("mean-floors-remainder-18-decides", base, mean_for_ratio(10801), 18),
        ("upper-clamp-exact-30000", base, mean_for_ratio(30000), 0),
        ("upper-clamp-saturated", base, 1_000, 0),
        ("slowest-ratio-zero-gives-8750", base, 6_000_000_000_000, 0),
        ("slow-10s", base, 10_000_000_000, 0),
        ("single-sample-no-interval", base, TICK_NS, 0, 1),
        ("min-target-easing-ceil-recovers", oracle.MIN_TARGET_BITS, 1_000_000_000, 0),
        ("min-target-hardening-clamps", oracle.MIN_TARGET_BITS, 250_000_000, 0),
        ("small-target-257-easing-ceil", 0x02010100, 600_000_000, 0),
        ("small-target-257-hardening-floor", 0x02010100, 400_000_000, 0),
        ("pow-limit-easing-clamps", oracle.POW_LIMIT_BITS, 1_000_000_000, 0),
        ("pow-limit-hardening", oracle.POW_LIMIT_BITS, 250_000_000, 0),
        ("interior-200fffff-easing", 0x200FFFFF, 700_000_000, 0),
    ]
    rows = []
    for case in cases:
        name, bits, mean, rem = case[:4]
        samples = case[4] if len(case) > 4 else WINDOW
        w = window(bits, mean, rem, samples)
        rows.append(dict(name=name, samples=[dict(timestamp_ns=str(t), bits=f"{b:#010x}") for t, b in w],
                         **d8(w)))
    # The 8000 clamp cannot bind at D=8: ratio >= 0 gives damped >= 10000 - 1250.
    floor_multiplier = 10_000 + trunc_div(0 - 10_000, DIVISOR)
    # Reciprocal closest to a half among reachable multipliers.
    reach = range(10_000 + trunc_div(-10_000, DIVISOR), 12_501)
    near_half = min((m for m in reach if m < 9200 or m > 10_800 or m == 10_000),
                    key=lambda m: abs(Fraction(100_000_000, m) % 1 - Fraction(1, 2)))
    notes = dict(min_reachable_multiplier=floor_multiplier,
                 exact_half_reciprocals=[m for m in reach if Fraction(100_000_000, m) % 1 == Fraction(1, 2)],
                 closest_to_half=dict(multiplier=near_half,
                                      fraction=str(Fraction(100_000_000, near_half) % 1),
                                      reciprocal=round_half_up(Fraction(100_000_000, near_half))))
    return rows, notes


def build():
    rows, scan = header_rows()
    work, total, adjacent = work_rows()
    retarget, notes = retarget_rows()
    return dict(
        algorithm="pulsehash-v1.1",
        kind="POW-01 boundary, Q64 work and D=8 retarget reference",
        generator="scripts/pulsehash_boundary_d8_q64.py --generate",
        work_rules_sha256="aefa0aba21c331ddaa00269f771c4de68d7a646a5543f069f641a5785101eab6",
        rules=dict(compare="unsigned big-endian digest <= target",
                   work="floor(2^(256+p)/(T+1)), p in {0,64}",
                   divisor=DIVISOR, window=WINDOW, tick_ns=TICK_NS),
        comparison=comparison_rows(),
        headers=dict(bits=f"{HEADER_BITS:#010x}", scan=scan, vectors=rows),
        work_q64=dict(rows=work, checked_sum_q64=total, adjacent_q0_collision=adjacent),
        retarget_d8=dict(rows=retarget, notes=notes),
    )


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--generate")
    ap.add_argument("--self-test")
    args = ap.parse_args()
    doc = json.dumps(build(), indent=2) + "\n"
    if args.generate:
        Path(args.generate).write_text(doc)
        print(f"wrote {args.generate}")
    if args.self_test:
        ok = Path(args.self_test).read_text() == doc
        print(("PASS" if ok else "FAIL") + f" regenerated {args.self_test}")
        return 0 if ok else 1
    return 0


if __name__ == "__main__":
    sys.exit(main())

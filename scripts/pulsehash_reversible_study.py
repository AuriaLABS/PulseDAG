#!/usr/bin/env python3
"""PQ-13 logical resource model for fixed templates. No production imports."""
import json

from pulsehash_fork_study import LABEL
from pulsehash_identity_study import FIXTURES
from pulsehash_v1_1_oracle import chain_matrix

WIDTH = 14
MASK = (1 << WIDTH) - 1


def increment(value, control, shift):
    """Simulate a controlled increment on the high suffix, with clean carries."""
    bits = [(value >> i) & 1 for i in range(WIDTH)]
    carries = [control] + [0] * (WIDTH - shift - 1)
    gates = 0
    for i in range(len(carries) - 1):
        carries[i + 1] ^= carries[i] & bits[shift + i]
        gates += 1
    for i in reversed(range(len(carries))):
        bits[shift + i] ^= carries[i]
        if i:
            carries[i] ^= carries[i - 1] & bits[shift + i - 1]
            gates += 1
    if any(carries[1:]):
        raise ValueError("dirty carry")
    return sum(bit << i for i, bit in enumerate(bits)), gates


def row_cost(row, inputs):
    if len(row) != 64 or any(not 0 <= c < 16 for c in row):
        raise ValueError("unexpected coefficient")
    total = gates = 0
    for coefficient, nibble in zip(row, inputs):
        for a in range(4):
            if coefficient & (1 << a):
                for b in range(4):
                    total, cost = increment(total, (nibble >> b) & 1, a + b)
                    gates += cost
    if total != sum(x * y for x, y in zip(row, inputs)):
        raise ValueError("row sum mismatch")
    return gates


def resources(rounds, matrix_cost):
    # Two nonce-dependent single-block calls, then reverse both.
    layers = 4 * rounds
    return (1600 * layers + 2 * matrix_cost,
            5 * layers + 2 * matrix_cost,
            64 + 1600 * (2 * rounds + 2) + (64 * WIDTH if matrix_cost else 0))


def main():
    if len(LABEL) + 1 + 40 >= 136 or 64 * 15 * 15 > MASK:
        raise ValueError("framing or accumulator bound changed")
    for shift in range(7):
        for control in (0, 1):
            for value in (0, 1, 255, 1023, MASK - (1 << shift), MASK):
                result, count = increment(value, control, shift)
                if result != (value + (control << shift)) & MASK or count != 2 * (13 - shift):
                    raise ValueError("increment mismatch")
    cases = json.loads((FIXTURES / "pulsehash_v1_1_mixed.json").read_text())
    pins = {(False, 0): (1387960, 1311400, 42560),
            (False, 64): (1393784, 1317224, 42560),
            (True, 0): (153600, 480, 80064),
            (True, 64): (153600, 480, 80064)}
    for case in cases:
        key = case["control"], case["precision"]
        cost = 0
        if not case["control"]:
            matrix = chain_matrix(case["chain"])
            if len(matrix) != 64:
                raise ValueError("unexpected row count")
            for row in matrix:
                trial = row_cost(row, list(range(16)) * 4)
                if row_cost(row, [15] * 64) != trial:
                    raise ValueError("input-dependent schedule")
                cost += trial
        counts = resources(24 if case["control"] else 12, cost)
        if pins.pop(key) != counts:
            raise ValueError("resource pin mismatch")
        print(f"PASS reversible {key} matrix_forward={cost} CCX/depth/wires={counts}")
    if pins:
        raise ValueError("missing profiles")


if __name__ == "__main__":
    main()

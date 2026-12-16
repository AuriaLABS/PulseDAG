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


def compare_digest(value, target, width, tree):
    """Return <= and logical CCX costs including reversal of the predicate."""
    if width < 1 or width & (width - 1) or not 0 <= min(value, target) <= max(value, target) < 1 << width:
        raise ValueError("invalid comparison")
    pairs = []
    for i in reversed(range(width)):
        x, t = (value >> i) & 1, (target >> i) & 1
        pairs.append((x & (1 - t), 1 ^ x ^ t))
    if not tree:
        greater = pairs[-1][0]
        for high, equal in reversed(pairs[:-1]):
            greater = high ^ (equal & greater)
        return not greater, 2 * (width - 1), 2 * (width - 1)
    levels = 0
    while len(pairs) > 1:
        pairs = [(h ^ (e & low), e & same)
                 for (h, e), (low, same) in zip(pairs[::2], pairs[1::2])]
        levels += 1
    return not pairs[0][0], 4 * (width - 1), 4 * levels


def zero_phase(nonce):
    levels = [[1 ^ ((nonce >> i) & 1) for i in range(64)]]
    while len(levels[-1]) > 1:
        layer = levels[-1]
        levels.append([a & b for a, b in zip(layer[::2], layer[1::2])])
    phase = levels[-1][0]
    gates = 0
    for i in reversed(range(1, len(levels))):
        for j in range(len(levels[i])):
            levels[i][j] ^= levels[i - 1][2 * j] & levels[i - 1][2 * j + 1]
            gates += 2
        if any(levels[i]):
            raise ValueError("dirty reflection workspace")
    return phase, gates, 2 * (len(levels) - 1)


def check_predicates():
    for nonce in [0, (1 << 64) - 1] + [1 << i for i in range(64)]:
        if zero_phase(nonce) != (int(nonce == 0), 126, 12):
            raise ValueError("zero reflection mismatch")
    for value in range(256):
        for target in range(256):
            for tree in (False, True):
                if compare_digest(value, target, 8, tree)[0] != (value <= target):
                    raise ValueError("inclusive predicate mismatch")
    for bit in range(256):
        target = 1 << bit
        for tree in (False, True):
            for value in (target - 1, target, target + 1):
                if compare_digest(value, target, 256, tree)[0] != (value <= target):
                    raise ValueError("digest boundary mismatch")
    # Three disjoint-control layers per chi row, each output written once.
    layers = ((0, 2), (1, 3), (4,))
    if sorted(x for layer in layers for x in layer) != list(range(5)):
        raise ValueError("missing chi output")
    for layer in layers:
        controls = {(x + offset) % 5 for x in layer for offset in (1, 2)}
        if len(controls) != 2 * len(layer):
            raise ValueError("shared chi control")


def iteration(rows, tree):
    rounds = 12 if rows else 24
    gates, _, width = resources(rounds, sum(rows))
    # Reuse idle second-stage wires for the fanout and carry registers.
    if rows:
        temporary = 64 + 1600 * (rounds + 1) + 64 * WIDTH + 63 * 256 + 64 * 13
        width = max(width, temporary)
    # Leaf pairs and internal comparator outputs fit in the linear scratch.
    if width > 80064 or 2 * (256 + 255) > 1600:
        raise ValueError("wire cap exceeded")
    _, predicate, depth = compare_digest(0, 0, 256, tree)
    # Balanced 64-leaf zero reflection, including uncomputation.
    _, reflection, layers = zero_phase(0)
    gates += predicate + reflection
    depth += 4 * rounds * 3 + 2 * max(rows, default=0) + layers
    return gates, depth, width


def main():
    check_predicates()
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
        rows = []
        if not case["control"]:
            matrix = chain_matrix(case["chain"])
            if len(matrix) != 64:
                raise ValueError("unexpected row count")
            for row in matrix:
                trial = row_cost(row, list(range(16)) * 4)
                if row_cost(row, [15] * 64) != trial:
                    raise ValueError("input-dependent schedule")
                cost += trial
                rows.append(trial)
        serial, balanced = iteration(rows, False), iteration(rows, True)
        expected = {(False, 0): (1389106, 23804, 42560),
                    (False, 64): (1394930, 24500, 42560),
                    (True, 0): (154746, 332, 80064),
                    (True, 64): (154746, 332, 80064)}
        if balanced != expected[key] or serial != (balanced[0] - 510, balanced[1] + 478, balanced[2]):
            raise ValueError("iteration schedule mismatch")
        print(f"PASS iteration {key} serial={serial} tree={balanced}")
        counts = resources(24 if case["control"] else 12, cost)
        if pins.pop(key) != counts:
            raise ValueError("resource pin mismatch")
        print(f"PASS reversible {key} matrix_forward={cost} CCX/depth/wires={counts}")
    if pins:
        raise ValueError("missing profiles")


if __name__ == "__main__":
    main()

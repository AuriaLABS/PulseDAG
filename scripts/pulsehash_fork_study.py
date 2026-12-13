#!/usr/bin/env python3
"""Deterministic, header-only PulseHash fork probes. No daemon or network input."""
import hashlib
import json
import sys
from fractions import Fraction

import pulsehash_identity_study as identity
import pulsehash_v1_1_oracle as oracle
from native_v3_kheavyhash_oracle import canonical_header
from pulsehash_pq13_study import retarget, target

FIXTURE = identity.FIXTURES / "pulsehash_v1_1_forks.json"
LABEL = b"PulseDAG/PulseHash/round-study/v1"
TICK = identity.INTERVAL_NS
START = identity.TIME_NS


def shake24(pre, nonce):
    def stage(tag, message):
        return hashlib.shake_256(LABEL + bytes([tag]) + message).digest(32)

    return stage(3, stage(2, stage(1, pre) + nonce.to_bytes(8, "little")))


def credit(bits, precision):
    return (1 << (256 + precision)) // (target(bits) + 1)


def profile(control):
    if control:
        spec = hashlib.sha256(LABEL + b"/SHAKE256-24").digest()
    else:
        spec = hashlib.sha256(identity.PROFILE.read_bytes().replace(b"\r\n", b"\n")).digest()
    return identity.identity("study-testnet", 3, START, spec)


def run(control, precision):
    pins = profile(control)
    chain, root = pins["chain"], pins["genesis"]
    matrix = None if control else oracle.chain_matrix(chain)
    records = {root: identity.genesis(START)}
    paths = {root: [root]}
    transcript = hashlib.sha256()
    rows = []
    credited = 0
    exact = Fraction()

    def add(parents, selected, height, elapsed_ns, score):
        nonlocal credited, exact
        history = paths[selected][-20:]
        delta = records[selected]["timestamp_ns"] - records[history[0]]["timestamp_ns"]
        mean = delta // (len(history) - 1) if len(history) > 1 else TICK
        bits = retarget(records[selected]["difficulty"], mean)["next_bits"]
        header = dict(identity.genesis(START + elapsed_ns), height=height, blue_score=score,
                      parents=sorted(parents), difficulty=bits)
        pre = canonical_header(header, chain, False)
        for nonce in range(1024):
            digest = shake24(pre, nonce) if control else oracle.digest(matrix, pre, nonce)
            if int.from_bytes(digest, "big") <= target(bits):
                break
        else:
            raise ValueError("fixture nonce budget exhausted")
        header["nonce"] = nonce
        block = hashlib.sha256(canonical_header(header, chain, True)).hexdigest()
        transcript.update(bytes.fromhex(block) + digest)
        records[block] = header
        rows.append([bits, nonce])
        paths[block] = paths[selected] + [block]
        # All four fork blocks are blue at K=3 in this fixed topology.
        credited += credit(bits, precision)
        exact += Fraction(1 << 256, target(bits) + 1)
        return block

    tips = []
    for step in (TICK // 2, TICK):
        first = add([root], root, 1, step, 1)
        tips.append(add([first], first, 2, 2 * step, 2))

    def weight(tip):
        return sum(credit(records[b]["difficulty"], precision) for b in paths[tip][1:])

    # The tips have equal height and score. Lowest block ID breaks a work tie.
    best = min(tips, key=lambda tip: (-weight(tip), tip))
    tip = add(tips, best, 3, 3 * TICK, 5)
    for height in range(4, 31):
        tip = add([tip], tip, height, height * TICK, height + 2)
    if len(rows) != 32 or not 0 <= exact * (1 << precision) - credited < 32:
        raise ValueError("unexpected work truncation")
    return dict(control=control, fraction_bits=precision, chain=chain, genesis=root,
                tips=tips, weights=[str(weight(tip)) for tip in tips], selected=best,
                bits_nonce=rows, tip=tip, total=str(credited), transcript=transcript.hexdigest())


def check_precision():
    # The 23-bit mantissa and the current PoW limit make 22 fraction
    # bits sufficient per target. Include the transitions between exponents.
    easy = oracle.POW_LIMIT_BITS
    if credit(easy - 1, 21) != credit(easy - 2, 21):
        raise ValueError("missing 21-bit counterexample")
    pairs = [(easy - 2, easy - 1), (easy - 1, easy)]
    for exponent in range(4, 33):
        pairs.append((((exponent - 1) << 24) | 0x7fffff, (exponent << 24) | 0x008000))
    for hard, soft in pairs:
        if credit(hard, 22) <= credit(soft, 22):
            raise ValueError("target separation failed")

    # Arithmetic only. No claim these target sequences follow a retarget path.
    bits = [0x207ffff8 - i for i in range(4)]
    scaled = [credit(b, 64) for b in bits]
    exact = [Fraction(1 << 256, target(b) + 1) for b in bits]
    if scaled[0] + 3 * scaled[2] != 3 * scaled[1] + scaled[3]:
        raise ValueError("missing scaled aggregate tie")
    if exact[0] + 3 * exact[2] >= 3 * exact[1] + exact[3]:
        raise ValueError("aggregate tie must have unequal exact sums")


def study():
    check_precision()
    cases = [run(control, p) for control in (False, True) for p in (0, 64)]
    for plain, scaled in ((cases[0], cases[1]), (cases[2], cases[3])):
        if not (plain["tips"] == scaled["tips"] and plain["weights"] == ["4", "4"]
                and scaled["selected"] == scaled["tips"][0]
                and int(scaled["weights"][0]) > int(scaled["weights"][1])):
            raise ValueError("fork prefix or work precision mismatch")
    if cases[0]["chain"] == cases[2]["chain"] or cases[0]["selected"] == cases[1]["selected"]:
        raise ValueError("missing domain separation or original tie")
    return cases


def main():
    cases = study()
    if sys.argv[1:] == ["--emit"]:
        print(json.dumps(cases, indent=2))
        return
    if sys.argv[1:] or cases != json.loads(FIXTURE.read_text(encoding="utf-8")):
        raise ValueError("fork study mismatch")
    print("PASS 31 compact pairs, 21-bit counterexample and 64-bit aggregate tie")
    for row in cases:
        winner = (250, 500)[row["tips"].index(row["selected"])]
        name = "SHAKE24" if row["control"] else "matrix"
        print(f"PASS {name} fraction={row['fraction_bits']} winner={winner}ms "
              f"merge_bits={row['bits_nonce'][4][0]:#010x} tip={row['tip']}")


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Deterministic, header-only PulseHash fork probes. No daemon or network input."""
import hashlib
import json
import sys
from fractions import Fraction

import pulsehash_identity_study as identity
import pulsehash_v1_1_oracle as oracle
from native_v3_header_hash_oracle import canonical_material as canonical_header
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


def algorithm_digest(control):
    if control:
        return hashlib.sha256(LABEL + b"/SHAKE256-24").digest()
    return hashlib.sha256(identity.PROFILE.read_bytes().replace(b"\r\n", b"\n")).digest()


def profile(control):
    return identity.identity("study-testnet", 3, START, algorithm_digest(control))


def run(control, precision, red):
    pins = profile(control)
    chain, root = pins["chain"], pins["genesis"]
    matrix = None if control else oracle.chain_matrix(chain)
    records = {root: identity.genesis(START)}
    paths = {root: [root]}
    transcript = hashlib.sha256()
    rows = []

    def add(parents, selected, height, elapsed_ns, score, below=None):
        history = paths[selected][-20:]
        delta = records[selected]["timestamp_ns"] - records[history[0]]["timestamp_ns"]
        mean = delta // (len(history) - 1) if len(history) > 1 else TICK
        bits = retarget(records[selected]["difficulty"], mean)["next_bits"]
        header = dict(identity.genesis(START + elapsed_ns), height=height, blue_score=score,
                      parents=sorted(parents), difficulty=bits)
        pre = canonical_header(header, chain, False)
        for nonce in range(1024):
            digest = shake24(pre, nonce) if control else oracle.digest(matrix, pre, nonce)
            if int.from_bytes(digest, "big") > target(bits):
                continue
            header["nonce"] = nonce
            block = hashlib.sha256(canonical_header(header, chain, True)).hexdigest()
            if below is None or block < below:
                break
        else:
            raise ValueError("fixture nonce budget exhausted")
        transcript.update(bytes.fromhex(block) + digest)
        records[block] = header
        rows.append([bits, nonce])
        paths[block] = paths[selected] + [block]
        return block

    tips = []
    lengths = (5, 8) if red else (2, 2)
    for step, length in zip((TICK // 2, TICK), lengths):
        tip = root
        for height in range(1, length + 1):
            # Equal plain work is decided by the lowest ID. The slow branch must win
            # there, so that only the scaled work can choose the fast one.
            tie = tips[0] if tips and not red and height == length else None
            tip = add([tip], tip, height, height * step, height, tie)
        tips.append(tip)

    def weight(tip):
        return sum(credit(records[b]["difficulty"], precision) for b in paths[tip][1:])

    best = min(tips, key=lambda tip: (-weight(tip), -len(paths[tip]), tip))
    # K=3. In the 2+2 case each side block is incomparable to two selected
    # blocks. In the 5+8 case even the shorter path already exceeds K.
    score = len(paths[best]) if red else sum(lengths) + 1
    height = max(lengths) + 1
    tip = add(tips, best, height, height * TICK, score)
    for _ in range(31 - sum(lengths)):
        height += 1
        score += 1
        tip = add([tip], tip, height, height * TICK, score)
    included = paths[tip][1:] if red else [b for b in records if b != root]
    credited = sum(credit(records[b]["difficulty"], precision) for b in included)
    exact = sum(Fraction(1 << 256, target(records[b]["difficulty"]) + 1) for b in included)
    expected_score = 32
    if red:
        expected_score = 24 if precision else 27
    if len(included) != score or score != expected_score:
        raise ValueError("unexpected credited block count")
    if len(rows) != 32 or not 0 <= exact * (1 << precision) - credited < score:
        raise ValueError("unexpected work truncation")
    return dict(control=control, red=red, fraction_bits=precision, chain=chain, genesis=root,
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
    cases = [run(control, p, red) for red in (False, True)
             for control in (False, True) for p in (0, 64)]
    for plain, scaled in zip(cases[::2], cases[1::2]):
        expected = ["14", "16"] if plain["red"] else ["4", "4"]
        if not (plain["tips"] == scaled["tips"] and plain["weights"] == expected
                and plain["selected"] == plain["tips"][1]
                and scaled["selected"] == scaled["tips"][0]
                and int(scaled["weights"][0]) > int(scaled["weights"][1])):
            raise ValueError("fork prefix or work precision mismatch")
    if cases[0]["chain"] == cases[2]["chain"]:
        raise ValueError("missing domain separation")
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
        merge = 13 if row["red"] else 4
        print(f"PASS {name} fraction={row['fraction_bits']} winner={winner}ms "
              f"red={row['red']} merge_bits={row['bits_nonce'][merge][0]:#010x} tip={row['tip']}")


if __name__ == "__main__":
    main()

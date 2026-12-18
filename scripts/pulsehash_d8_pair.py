"""Re-mine two competing maturity pairs from a pinned K=3 or K=32 exchange."""
import hashlib
import json
from pathlib import Path
import sys

import native_v3_gd08_utxo_accounting_oracle as oracle
import pulsehash_mixed_study as s
from pulsehash_d8_maturity import supply

# The two complete source transcripts have distinct chains and genesis blocks.
INPUTS = {
    "37c1c06cd91b620a8b27a2709f0959edf5716b2d0fc903facc409d930343f27f": 6,
    "f2543d8ac056f567c98c0f77b3a129d9756f6caed398968b9e2dd6dfed3e1e09": 41,
}


def generate(data):
    join = INPUTS[hashlib.sha256(data).hexdigest()]
    blocks = json.loads(data)
    opening, release, spend = blocks[-3:]
    chain = opening["chain_id"]
    matrix = s.chain_matrix(chain)

    # Rebuild the two real settlement coins when neither has been spent.
    if join == 6:
        origins = sorted(blocks[:5], key=lambda b: b["hash"])[:2]
    else:
        arms = [blocks[i:i + 5] for i in range(0, 40, 5)]
        origins = min(arms, key=lambda a: a[-1]["hash"])[:2]
    coins = {}
    for score, block in enumerate(origins, 1):
        claim = block["transactions"][0]
        fields = ("PulseDAG:reward-settlement-outpoint:v3", chain, block["hash"], claim["txid"])
        txid = s.sha(b"".join(oracle.lp(field) for field in fields)).hex()
        coins[txid, 0] = oracle.row(txid, 0, claim["outputs"][0]["address"],
                                    supply(score) - supply(score - 1), True, block["header"]["height"])
        if score == 1 and oracle.state_root(coins) != release["header"]["state_root"]:
            raise ValueError("first settlement mismatch")
    unspent = oracle.state_root(coins)
    claim = spend["transactions"][:1]
    unsigned = dict(spend, transactions=claim, header=dict(
        spend["header"], state_root=unspent, merkle_root=s.witness_root([claim[0]["txid"]])))

    def mine(body, history, gap, high=None, forced=None):
        window = history[-20:]
        parent = window[-1]["header"]
        mean = (parent["timestamp_ns"] - window[0]["header"]["timestamp_ns"]) // 19
        bits = s.retarget(parent["difficulty"], mean, 8)["next_bits"]
        h = dict(body["header"], timestamp_ns=parent["timestamp_ns"] + gap,
                 parents=[window[-1]["hash"]], difficulty=bits if forced is None else forced)
        pre = s.canonical_header(h, chain, False)
        for nonce in range(4096):
            if int.from_bytes(s.digest(matrix, pre, nonce), "big") > s.target(h["difficulty"]):
                continue
            h["nonce"] = nonce
            digest = s.sha(s.canonical_header(h, chain, True)).hex()
            if high is None or high == (digest[0] >= "8"):
                return dict(body, header=h, hash=digest)
        raise ValueError("proof budget exhausted")

    # A shared 50 ms interval followed by another 50 ms leaves the D=8
    # deadband. A normal second interval leaves the original target in place.
    base = blocks[-23:-3]
    start = mine(opening, base, s.TICK // 10)
    base.append(start)
    out = dict(join=join, opening=start)
    for name, gap, high in (("slow", s.TICK, False), ("fast", s.TICK // 10, True)):
        first = mine(release, base, gap)
        history = base + [first]
        signed = mine(spend, history, s.TICK, high)
        plain = mine(unsigned, history, s.TICK, high)
        work = sum(s.credit(b["header"]["difficulty"], 64) for b in [first, signed])
        if signed["header"]["difficulty"] != plain["header"]["difficulty"]:
            raise ValueError("target depends on payment")
        out[name] = dict(release=first, signed=signed, plain=plain, work=work)
    if out["fast"]["work"] <= out["slow"]["work"]:
        raise ValueError("work must outweigh the smaller ID")
    # Both negative controls pass PoW at their own encoded target.
    fast = base + [out["fast"]["release"]]
    out["wrong_bits"] = mine(unsigned, fast, s.TICK, forced=out["slow"]["plain"]["header"]["difficulty"])
    bad = dict(unsigned, header=dict(unsigned["header"], state_root=spend["header"]["state_root"]))
    out["wrong_root"] = mine(bad, fast, s.TICK)
    return out


if __name__ == "__main__":
    if len(sys.argv) != 3:
        raise SystemExit("use SOURCE.json PAIRS.json")
    result = generate(Path(sys.argv[1]).read_bytes())
    # Keep Q64 sums outside JSON numeric decoders limited to 64 bits.
    for branch in ("slow", "fast"):
        entry = result[branch]
        entry["work"] = str(entry["work"])
        print(branch, entry["work"], hex(entry["signed"]["header"]["difficulty"]))
    with Path(sys.argv[2]).open("x", encoding="utf-8") as file:
        json.dump(result, file, sort_keys=True, separators=(",", ":"))

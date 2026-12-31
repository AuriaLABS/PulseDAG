"""Offline v3 integration vector. Regeneration uses public test seeds only."""
import hashlib
import json
from pathlib import Path
import struct
import sys
import tempfile

import native_v3_gd08_utxo_accounting_oracle as oracle
import pulsehash_d8_blue as blue_rule
import pulsehash_mixed_study as s
from pulsehash_d8_maturity import check_exchange_spend, supply

PINS = s.FIXTURES / "pulsehash_v1_1_k32_settlement.json"
LABEL = "k32-settlement-study"
K, WIDTH, DEPTH = 32, 8, 5


def identity():
    g = s.genesis(s.START)
    config = (b"PulseDAG/PulseHash/eligible-prefix/D8-D9/v1" + s.config_bytes(K)
              + s.sha(blue_rule.RULES.read_bytes().replace(b"\r\n", b"\n"))
              + struct.pack("<BBHI", 64, WIDTH, 128, 7200))
    recipe = s.canonical_header(g, LABEL, True)
    chain = s.commitment(LABEL, s.algorithm_digest(False), s.sha(config), recipe)
    root = s.sha(s.canonical_header(g, chain, True)).hex()
    return chain, root, s.sha(config).hex()


def generate(owner, *, keys=None, pins=None):
    chain, root, config = identity()
    binding = s.lp(chain.encode()) + bytes.fromhex(root)
    matrix = s.chain_matrix(chain)
    g = s.genesis(s.START)
    empty = oracle.state_root({})
    bits = g["difficulty"]
    if empty != g["state_root"]:
        raise ValueError("unexpected genesis")
    address = s.address(owner)
    ids, parents, past, bodies = [root], [[]], [{0}], []
    transcript = hashlib.sha256()
    # Newest first: time, target and score of the selected chain below each block.
    windows = [[(s.START, bits, 0)]]

    def mine(group, height, score, state=empty, payment=None, selected=None):
        slot = len(ids)
        record = struct.pack("<IHHB", 3, 0, 1, 1) + owner + bytes(16) + s.le(slot)
        claim = s.sha(s.lp(b"PulseDAG:reward-claim:v3:bin1") + binding + record).hex()
        txs = [dict(txid=claim, version=3, inputs=[], outputs=[dict(address=address, amount=0)],
                    fee=0, nonce=slot)]
        witnesses = [claim]
        if payment:
            txs.append(payment[0])
            witnesses.append(payment[1])
        # Each block is dated by its blue score, so the join, which merges 30 blue blocks, is
        # on target too. Only a rule that counts them keeps these bits.
        window = windows[group[0] if selected is None else selected]
        if blue_rule.blue(window)["next_bits"] != f"{bits:#010x}":
            raise ValueError("unexpected target")
        header = dict(g, parents=sorted(ids[p] for p in group), height=height, blue_score=score,
                      timestamp_ns=s.START + score * s.TICK, merkle_root=s.witness_root(witnesses),
                      state_root=state)
        pre = s.canonical_header(header, chain, False)
        for nonce in range(4096):
            if int.from_bytes(s.digest(matrix, pre, nonce), "big") <= s.target(bits):
                header["nonce"] = nonce
                break
        else:
            raise ValueError("nonce budget exhausted")
        h = s.sha(s.canonical_header(header, chain, True))
        transcript.update(h)
        ids.append(h.hex())
        windows.append([(header["timestamp_ns"], bits, score), *window][:20])
        bodies.append(dict(chain_id=chain, hash=h.hex(), header=header, transactions=txs))
        return slot

    # Eight disjoint arms. At equal targets and heights the lowest tip wins.
    # A ready child outranks each untouched arm, so each arm is consumed in full.
    arms = []
    for _ in range(WIDTH):
        arm = []
        for height in range(1, DEPTH + 1):
            group = [arm[-1] if arm else 0]
            i = mine(group, height, height)
            parents.append(group)
            past.append(past[group[0]] | {i})
            arm.append(i)
        arms.append(arm)
    selected = min(arms, key=lambda a: ids[a[-1]])
    others = sorted((a for a in arms if a != selected), key=lambda a: ids[a[0]])
    # An additional arm faces m*DEPTH incomparable blues for m accepted arms.
    blue = set(selected).union(*others[:K // DEPTH])
    tips = [a[-1] for a in arms]
    join = mine(tips, DEPTH + 1, len(blue) + 1, selected=selected[-1])
    parents.append(tips)
    past.append(set(range(join + 1)))
    rows = []
    order = s.order_digest(chain, ids, [0, *selected, join], parents, past, blue, rows=rows)
    red = [name for _, name, role in rows if role == "MergeRed"]
    if len(red) != 5 or len(rows) != 41 or rows[0][0] != selected[0]:
        raise ValueError("unexpected fork")
    rewards = []
    for score, (i, block, role) in enumerate(rows[:2], 1):
        if role != "Selected":
            raise ValueError("unexpected initial reward owner")
        b = bodies[i - 1]
        fields = ("PulseDAG:reward-settlement-outpoint:v3", chain, block, b["transactions"][0]["txid"])
        txid = s.sha(b"".join(oracle.lp(field) for field in fields)).hex()
        rewards.append(oracle.row(txid, 0, address, supply(score) - supply(score - 1),
                                  True, b["header"]["height"]))
    first, second = rewards
    if keys:
        spend, tx = s.signed_spend(keys, binding, first["txid"], 8801, first["amount"] - 1, owner)
    else:
        spend, tx = pins["spend"], pins["tx"]
    check_exchange_spend(tx, owner, binding, first, spend)
    view, edges, tip = {}, [], join
    for score in range(len(blue) + 2, 7203):
        height = bodies[tip - 1]["header"]["height"] + 1
        payment = None
        if score == 7201:
            view[(first["txid"], 0)] = first
        if score == 7202:
            del view[(first["txid"], 0)]
            view[(spend[0], 0)] = oracle.row(spend[0], 0, address, first["amount"] - 1, False, height)
            view[(second["txid"], 0)] = second
            payment = (tx, spend[1])
        state = oracle.state_root(view) if view else empty
        tip = mine([tip], height, score, state, payment)
        if score >= 7200:
            balance = sum(coin["amount"] for coin in view.values())
            fees = int(score == 7202)
            released = supply(score - 7200)
            if balance + fees != released:
                raise ValueError("maturity conservation failed")
            edges.append(dict(score=score, height=height, tip=ids[tip], root=state, issued=supply(score),
                              reserved=supply(score) - released + fees, balance=balance, fees=fees))
    expected = dict(chain=chain, genesis=root, start=s.START, config=config, owner=owner.hex(),
                    join=ids[join], selected=ids[selected[-1]], order=order, red=red,
                    join_supply=supply(36), edges=edges, spend=spend, tx=tx, transcript=transcript.hexdigest())
    return expected, bodies


def witness_pins(keys, owner):
    """Re-sign the same payment and solve the two sides of the equal-work tie."""
    pins = json.loads(PINS.read_text(encoding="utf-8"))
    other, bodies = generate(owner, keys=keys)
    txid, wtxid = other["spend"]
    if (txid != pins["spend"][0] or wtxid == pins["spend"][1]
            or other["edges"][:2] != pins["edges"][:2]
            or other["edges"][2]["root"] != pins["edges"][2]["root"]):
        raise ValueError("unexpected alternate spend")
    chain, tip = pins["chain"], pins["edges"][2]["tip"]
    header = bodies[-1]["header"].copy()
    matrix = s.chain_matrix(chain)
    pre = s.canonical_header(header, chain, False)
    pair = {}
    for nonce in range(4096):
        if int.from_bytes(s.digest(matrix, pre, nonce), "big") > s.target(header["difficulty"]):
            continue
        header["nonce"] = nonce
        block = s.sha(s.canonical_header(header, chain, True)).hex()
        if block == tip:
            raise ValueError("witness change did not change block identity")
        pair.setdefault("lower" if block < tip else "higher", [nonce, block])
        if len(pair) == 2:
            return dict(txid=txid, wtxid=wtxid, root=header["merkle_root"], **pair)
    raise ValueError("missing sibling in the nonce budget")


def main(args):
    if args in (["--emit"], ["--emit-witness"]):
        with tempfile.TemporaryDirectory() as tmp:
            alternate = args == ["--emit-witness"]
            keys = s.keypair(Path(tmp), 17, 17 ^ 0x5A, test_entropy=b"\x35"*32 if alternate else None)
            owner = hashlib.sha3_256(b"PulseDAG:pq-address:v1" + b"".join(map(s.lp, keys[0]))).digest()
            result = witness_pins(keys, owner) if alternate else generate(owner, keys=keys)[0]
            print(json.dumps(result, indent=2))
        return
    if len(args) != 2 or args[0] != "--exchange":
        raise SystemExit("use --emit, --emit-witness or --exchange FILE")
    pins = json.loads(PINS.read_text(encoding="utf-8"))
    actual, blocks = generate(bytes.fromhex(pins["owner"]), pins=pins)
    if len(blocks) != 7207 or json.dumps(actual, sort_keys=True) != json.dumps(pins, sort_keys=True):
        raise ValueError("K=32 signed maturity mismatch")
    with Path(args[1]).open("x", encoding="utf-8") as file:
        json.dump(blocks, file, separators=(",", ":"))
    print("PASS D8 K=32, 8 arms, 5 red, 7207 bodies and 7202 eligible positions")


if __name__ == "__main__":
    main(sys.argv[1:])

#!/usr/bin/env python3
"""Independent GD-08 ordinary-spend accounting diagnostic, NOT consensus.

Input JSON: opening (UTXO rows), blocks (in supplied canonical order, each
with id, role, height, txs). A UTXO row has txid/index/address/amount/coinbase/
height. Each tx has txid, inputs ([txid,index] pairs), outputs (address/amount
objects), and fee. If every block lists its parents, repetition and input
provenance are judged in that block's own past; without parents a repeated
transaction is rejected anywhere. Optional expected contains the exact result for both
hypotheses. Supplied roles, ordering, IDs and authorization are NOT verified.
No rewards, maturity, signatures, PoW, checkpoint or production authority.
Run --self-test or pass an export JSON path. Python standard library only.
"""
import argparse
import hashlib
import itertools
import json
from pathlib import Path


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def uint(value, bits=64):
    require(type(value) is int and 0 <= value < 2**bits, "invalid unsigned integer")
    return value


def string(value):
    require(isinstance(value, str) and bool(value), "invalid string")
    value.encode("utf-8")
    return value


def lp(value):
    data = value.encode("utf-8")
    return uint(len(data), 32).to_bytes(4, "little") + data


def outpoint(txid, index):
    return string(txid), uint(index, 32)


def row(txid, index, address, amount, coinbase, height):
    require(type(coinbase) is bool, "invalid coinbase flag")
    require(uint(amount) > 0, "zero output")
    return dict(txid=string(txid), index=uint(index, 32), address=string(address),
                amount=amount, coinbase=coinbase, height=uint(height))


def state_root(rows):
    # state.rs UTXO root framing; no index or authorization proof.
    data = bytearray(lp("PulseDAG:utxo-state-root:v1"))
    data += len(rows).to_bytes(8, "little")
    for (txid, index), coin in sorted(rows.items()):
        data += lp(txid) + index.to_bytes(4, "little") + lp(coin["address"])
        data += coin["amount"].to_bytes(8, "little") + bytes([coin["coinbase"]])
        data += coin["height"].to_bytes(8, "little")
    return hashlib.sha256(data).hexdigest()


def replay(export, eligible_only):
    live = {}
    for entry in export["opening"]:
        coin = row(**entry)
        key = outpoint(coin["txid"], coin["index"])
        require(key not in live, "duplicate opening outpoint")
        live[key] = coin
    initial = sum(c["amount"] for c in live.values())
    history = dict(live)
    seen_txids = {key[0] for key in live}
    opening_txids = {key[0] for key in live}
    seen_blocks = set()
    ancestry = any("parents" in block for block in export["blocks"])
    pasts, carriers = {}, {}
    accepted, skipped, fees = [], [], []
    for block in export["blocks"]:
        block_id = string(block["id"])
        require(block_id not in seen_blocks, "duplicate block")
        seen_blocks.add(block_id)
        past = set()
        if ancestry:
            for parent in block["parents"]:
                # Only the frozen genesis may be absent from the ordered blocks.
                past |= {string(parent)} | pasts.get(parent, set())
            pasts[block_id] = past
        role = block["role"]
        require(role in ("Selected", "MergeBlue", "MergeRed"), "unknown role")
        height = uint(block["height"])
        block_fee = 0
        for tx in block["txs"]:
            txid = string(tx["txid"])
            def visible(identity):
                if not ancestry:
                    return identity in seen_txids
                seen_in = carriers.get(identity, set())
                return (identity in opening_txids or block_id in seen_in
                        or bool(seen_in & past))
            require(not visible(txid), "duplicate transaction ID")
            inputs = [outpoint(*key) for key in tx["inputs"]]
            require(bool(inputs) and len(inputs) == len(set(inputs)), "empty or duplicate inputs")
            require(all(key in history and visible(key[0]) for key in inputs),
                    "unknown input provenance")
            repeated = txid in seen_txids
            seen_txids.add(txid)
            carriers.setdefault(txid, set()).add(block_id)
            outputs = [row(txid, i, output["address"], output["amount"], False, height)
                       for i, output in enumerate(tx["outputs"])]
            require(bool(outputs), "empty outputs")
            fee = uint(tx["fee"])
            input_total = uint(sum(history[key]["amount"] for key in inputs))
            output_total = uint(sum(coin["amount"] for coin in outputs))
            required_total = uint(output_total + fee)
            require(input_total == required_total,
                    "ordinary spend does not conserve value")
            excluded = eligible_only and role == "MergeRed"
            conflict = any(key not in live for key in inputs)
            if excluded or conflict:
                skipped.append([txid, "red-policy" if excluded else "unavailable-input"])
            else:
                for key in inputs:
                    del live[key]
                for coin in outputs:
                    live[outpoint(txid, coin["index"])] = coin
                accepted.append(txid)
                block_fee = uint(block_fee + fee)
            # Rejected outputs are historical accounting only, never spendable.
            # This does NOT establish cryptographic provenance for those outputs.
            for coin in outputs:
                key = outpoint(txid, coin["index"])
                if repeated:
                    require({**history[key], "height": height} == coin,
                            "repeated transaction changed its outputs")
                else:
                    require(key not in history, "output identity reused")
                    history[key] = coin
        fees.append([block_id, block_fee])
    total_fee = sum(value for _, value in fees)
    balance = sum(coin["amount"] for coin in live.values())
    require(balance + total_fee == initial, "ordinary-prefix conservation failed")
    return dict(accepted=accepted, skipped=skipped, fees_by_block=fees,
                total_fee=total_fee, balance=balance, opening_balance=initial,
                state_root=state_root(live),
                final_rows=[coin for _, coin in sorted(live.items())])


def evaluate(export):
    return {"all_envelopes": replay(export, False),
            "eligible_only": replay(export, True)}


def self_test():
    opening = [row(key, 0, "fixture", amount, False, 0)
               for key, amount in (("S", 1000), ("U", 257), ("R", 100))]
    def spend(txid, inputs, amount, fee):
        return dict(txid=txid, inputs=[[key, 0] for key in inputs],
                    outputs=[dict(address="fixture", amount=amount)], fee=fee)
    blocks = [
        dict(id="A", role="Selected", height=1, txs=[spend("a", ["S"], 990, 10)]),
        dict(id="B", role="MergeRed", height=1,
             txs=[spend("b", ["S", "U"], 1240, 17), spend("r", ["R"], 96, 4)]),
        dict(id="C", role="MergeBlue", height=2, txs=[spend("c", ["a"], 987, 3)]),
        dict(id="D", role="MergeRed", height=2, txs=[spend("d", ["b"], 1235, 5)]),
        dict(id="T", role="Selected", height=3, txs=[spend("t", ["U"], 250, 7)]),
    ]
    baseline = evaluate(dict(opening=opening, blocks=blocks))
    a, b = baseline["all_envelopes"], baseline["eligible_only"]
    require((a["balance"], a["total_fee"], a["accepted"]) == (1333, 24, ["a", "r", "c", "t"]), "all-envelope mismatch")
    require((b["balance"], b["total_fee"], b["accepted"]) == (1337, 20, ["a", "c", "t"]), "eligible-only mismatch")
    require(a["state_root"] == "32df99d2255f9b4243d6fa1e5d9cd034de88da3bab23baa2dd4fc8f79f7a0581", "all-envelope root mismatch")
    require(b["state_root"] == "4582214089975c5e9a7c1b162533f9f8bc43a65b8cd47edbb4e34fc3c886ec36", "eligible-only root mismatch")
    for permutation in itertools.permutations(opening):
        require(evaluate(dict(opening=list(permutation), blocks=blocks)) == baseline,
                "opening order changed replay")
    for bad in [
        dict(opening=opening + opening[:1], blocks=blocks),
        dict(opening=opening, blocks=[dict(blocks[0], txs=[spend("z", ["S", "S"], 1990, 10)])]),
        dict(opening=opening, blocks=[dict(blocks[0], txs=[spend("z", ["S"], 989, 10)])]),
        dict(opening=opening, blocks=[dict(blocks[0], txs=[spend("z", ["missing"], 990, 10)])]),
    ]:
        try:
            evaluate(bad)
        except ValueError:
            continue
        raise ValueError("invalid fixture accepted")
    # One transaction in parallel blocks: settled once; a red copy cannot
    # suppress the eligible one; own-past repeats and cross-branch spends fail.
    shared = spend("a", ["S"], 990, 10)
    child = spend("c", ["a"], 987, 3)
    def block(name, role, height, parents, txs):
        return dict(id=name, role=role, height=height, parents=parents, txs=txs)
    red = block("R", "MergeRed", 1, ["G"], [shared])
    main_line = block("M", "Selected", 2, ["G"], [shared])
    joined = block("J", "Selected", 3, ["R", "M"], [child])
    merged = evaluate(dict(opening=opening, blocks=[red, main_line, joined]))
    for result, skip, height_fees in (
            (merged["all_envelopes"], "unavailable-input", [["R", 10], ["M", 0], ["J", 3]]),
            (merged["eligible_only"], "red-policy", [["R", 0], ["M", 10], ["J", 3]])):
        require(result["accepted"] == ["a", "c"] and result["skipped"] == [["a", skip]]
                and result["fees_by_block"] == height_fees, "cross-branch repeat mismatch")
    for blocks_ in ([red, dict(main_line, parents=["R"])],
                    [red, dict(main_line, txs=[child])],
                    [dict(red, txs=[shared, shared])]):
        try:
            evaluate(dict(opening=opening, blocks=blocks_))
        except ValueError:
            continue
        raise ValueError("invalid cross-branch fixture accepted")
    # Rust transaction accounting rejects overflow even when every individual
    # coin and the mathematical (unbounded Python) conservation equation fit.
    maximum = 2**64 - 1
    big = [row(key, 0, "fixture", maximum, False, 0) for key in ("X", "Y")]
    overflow_cases = [
        (big, dict(txid="z", inputs=[["X", 0], ["Y", 0]],
                   outputs=[dict(address="fixture", amount=maximum)] * 2, fee=0)),
        (big[:1], dict(txid="z", inputs=[["X", 0]],
                       outputs=[dict(address="fixture", amount=maximum),
                                dict(address="fixture", amount=1)], fee=0)),
        (big[:1], spend("z", ["X"], maximum, 1)),
    ]
    for coins, tx in overflow_cases:
        for eligible_only in (False, True):
            try:
                replay(dict(opening=coins, blocks=[dict(blocks[0], txs=[tx])]), eligible_only)
            except ValueError as error:
                require(str(error) == "invalid unsigned integer", "overflow must fail the u64 bound")
            else:
                raise ValueError("overflow fixture accepted")
    # Exact upper bound remains representable; do not reject u64::MAX itself.
    edge = evaluate(dict(opening=big[:1], blocks=[dict(blocks[0], txs=[
        spend("z", ["X"], maximum - 1, 1)])]))
    for result in edge.values():
        require(result["balance"] == maximum - 1 and result["total_fee"] == 1,
                "u64 boundary mismatch")
    print("PASS: GD-08 diagnostic; two policies, six opening permutations, cross-branch repeats, ten negative cases and u64 boundary")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("export", nargs="?", type=Path)
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    if args.self_test:
        self_test()
    elif args.export:
        export = json.loads(args.export.read_text(encoding="utf-8"))
        result = evaluate(export)
        if "expected" in export:
            require(result == export["expected"], "export comparison mismatch")
        print(json.dumps(result, sort_keys=True, indent=2))
    else:
        parser.error("choose --self-test or provide an export")


if __name__ == "__main__":
    main()

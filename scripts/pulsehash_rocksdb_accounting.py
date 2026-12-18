"""Cross-check ordinary spends in the two restored matrix Q64 D=8 fixtures.

Run only after the Rust replay has checked the signed checkpoint, witnesses,
PoW, state and exact recovered bodies. No rewards or maturity decisions.
"""
import copy
import hashlib
import json

import native_v3_gd08_utxo_accounting_oracle as oracle
import pulsehash_mixed_study as study


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def ordinary_block(block, name, role):
    require(block["hash"] == name, "restored block ID differs from pinned order")
    txs = block["transactions"]
    require(txs and not txs[0]["inputs"], "missing leading claim")
    spends = []
    for tx in txs[1:]:
        inputs = [item["previous_output"] for item in tx["inputs"]]
        spends.append(dict(txid=tx["txid"], fee=tx["fee"], outputs=tx["outputs"],
                           inputs=[[prev["txid"], prev["index"]] for prev in inputs]))
    return dict(id=name, role=role, height=block["header"]["height"], txs=spends)


def compare(blocks, rows, pin, conflict):
    count = len(rows)
    require(count in (16, 32) and sorted(n for n, _, _ in rows) == list(range(1, count + 1)),
            "incomplete accounting order")
    ordered = [ordinary_block(blocks[n - 1], name, role) for n, name, role in rows]
    opening = oracle.row(study.FUNDING, 0, pin["address"], 100, False, 0)
    reports = oracle.evaluate(dict(opening=[opening], blocks=ordered))

    # These schedules describe the two fixed fixtures only. The order and
    # roles above are derived independently of the block file names.
    first = 5 if conflict else 10
    winners = [first] if count == 16 else [first, 17, 32]
    ids = [pair[0] for pair in pin["spends"]]
    accepted = [ids[0]] if count == 16 else [ids[0], *ids[-2:]]
    fees = [[name, int(slot in winners)] for slot, name, _ in rows]
    height = blocks[winners[-1] - 1]["header"]["height"]
    last = oracle.row(accepted[-1], 0, pin["address"], 100 - len(winners), False, height)
    root = pin["checkpoint_state" if count == 16 else "state"]
    require(root == blocks[count - 1]["header"]["state_root"], "wrong endpoint root")

    for hypothesis in ("all_envelopes", "eligible_only"):
        skips = []
        if conflict:
            reason = "red-policy" if hypothesis == "eligible_only" else "unavailable-input"
            skips = [[ids[1], "unavailable-input"], [ids[2], reason]]
        expected = dict(accepted=accepted, skipped=skips, fees_by_block=fees,
                        total_fee=len(winners), balance=last["amount"], opening_balance=100,
                        state_root=root, final_rows=[last])
        require(reports[hypothesis] == expected, f"D=8 accounting mismatch for {hypothesis}")
    return reports


def compare_rust(report, reports, blocks, rows, pin):
    count = len(rows)
    expected = {
        "order_digest": pin["checkpoint_order" if count == 16 else "final_order"],
        "ordered": [[name, role, blocks[slot - 1]["header"]["height"]]
                    for slot, name, role in rows],
        **reports,
    }
    # Keep JSON booleans distinct from integer 0 and 1.
    require(json.dumps(report, sort_keys=True) == json.dumps(expected, sort_keys=True),
            "D=8 Rust and Python ordinary accounting differ")


def check_rust_mutations(report, reports, blocks, rows, pin):
    def reject(label, changed):
        try:
            compare_rust(changed, reports, blocks, rows, pin)
        except ValueError:
            return
        raise RuntimeError(f"ignored Rust result change: {label}")

    bad = copy.deepcopy(report)
    bad["ordered"].reverse()
    reject("order", bad)
    reject("digest", dict(report, order_digest="00" * 32))
    bad = copy.deepcopy(report)
    bad["all_envelopes"]["fees_by_block"][-1][1] += 1
    reject("fee", bad)
    bad = copy.deepcopy(report)
    bad["eligible_only"]["skipped"][-1][1] = "unavailable-input"
    reject("red exclusion reason", bad)
    print("PASS D8 Rust report rejected order, digest, fee and exclusion mutations")


def check_mutations(blocks, rows, pin):
    # Exercise the accounting boundary separately from Rust's signature checks.
    # None of these mutations are written back to the restored files.
    def reject(label, bodies, order):
        try:
            compare(bodies, order, pin, True)
        except ValueError:
            return
        raise RuntimeError(f"accepted D=8 accounting mutation: {label}")

    bad = copy.deepcopy(blocks)
    bad[16]["transactions"][1]["fee"] += 1
    reject("fee", bad, rows)
    bad = copy.deepcopy(blocks)
    bad[-1]["header"]["state_root"] = "00" * 32
    reject("root", bad, rows)
    swapped = list(rows)
    i, j = [pos for pos, (slot, _, _) in enumerate(rows) if slot in (5, 6)]
    swapped[i], swapped[j] = swapped[j], swapped[i]
    reject("conflict winner", blocks, swapped)
    wrong = [(n, name, "MergeBlue" if n == 7 else role) for n, name, role in rows]
    reject("red role", blocks, wrong)
    print("PASS D8 accounting rejected fee, root, order and role mutations")


def check_restored(restored):
    pins = json.loads(study.D8_FIXTURE.read_text(encoding="utf-8"))
    require(len(pins) == 2, "expected two D=8 histories")
    for index, pin in enumerate(pins, 8):
        conflict = index == 9
        orders = {}
        computed = study.run(False, 64, pins=pin, conflict=conflict, divisor=8, orders=orders)
        require(computed == pin, "D=8 history differs from independent pins")
        folder = restored / str(index)
        raw = (folder / "checkpoint").read_bytes()
        require(hashlib.sha256(raw).hexdigest() == pin["snapshot"], "wrong checkpoint")
        blocks = json.loads(raw)
        require(len(blocks) == 16, "wrong checkpoint length")
        blocks.extend(json.loads((folder / f"block-{n}").read_bytes()) for n in range(17, 33))
        require(all(b["chain_id"] == pin["chain"] for b in blocks), "foreign chain")
        for count in (16, 32):
            reports = compare(blocks, orders[count], pin, conflict)
            rust = json.loads((folder / f"gd08-{count}.json").read_bytes())
            compare_rust(rust, reports, blocks, orders[count], pin)
            if conflict and count == 32:
                check_rust_mutations(rust, reports, blocks, orders[count], pin)
            payload = json.dumps(rust, sort_keys=True, separators=(",", ":"))
            print(f"GD08_D8_REPORT {index} {count} {payload}")
            summary = reports["all_envelopes"]
            fees, balance, root = summary["total_fee"], summary["balance"], summary["state_root"]
            print(f"PASS D8 Rust/Python history={index} slots={count} order={rust['order_digest']}")
            print(f"PASS D8 accounting history={index} slots={count} hypotheses=2 "
                  f"fees={fees} balance={balance} root={root}")
        if conflict:
            check_mutations(blocks, orders[32], pin)

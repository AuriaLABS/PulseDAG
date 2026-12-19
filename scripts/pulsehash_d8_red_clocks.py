"""Generate offline GD-08 DAGs with matching timestamps and target work."""
import hashlib
import json
from pathlib import Path
import sys

import pulsehash_mixed_study as s
from pulsehash_rocksdb_accounting import early_supply

FIXTURE = s.FIXTURES / "pulsehash_v1_1_atomic_d8.json"
WIDTH_DIGEST = "91642e691f8f2b2b2fca9c5245cc68e97e4d9173e77148dca9680ee9b65c6553"


def replay(fixture, matrix, widths, separate):
    chain, root, genesis = (fixture[k] for k in ("chain", "root", "genesis"))
    binding = s.lp(chain.encode()) + bytes.fromhex(root)
    ids, headers, parents = [root], [genesis], [[]]
    past, blue, path, work = [{0}], [{0}], [[0]], [0]
    blocks = []
    previous = [0]

    def priority(j):
        return -work[j], -len(blue[j]), -headers[j]["height"], ids[j]

    def fits(group):
        # Recount all incomparable pairs instead of maintaining counters.
        return all(sum(i not in past[j] and j not in past[i] for j in group) <= s.K
                   for i in group)

    for height, width in enumerate(widths, 1):
        layer = []
        # Identical per-height times even when the previous layer is split.
        time = s.START + min(height, 4) * s.TICK + max(0, height - 4) * (s.TICK // 2)
        for lane in range(width):
            i = len(ids)
            group = [previous[lane]] if height in separate else previous
            selected = min(group, key=priority)
            ancestors = set.union(*(past[j] for j in group))
            pending = ancestors - past[selected]
            accepted = blue[selected].copy()
            while pending:
                ready = [j for j in pending if not pending.intersection(parents[j])]
                j = min(ready, key=priority)
                if fits(accepted | {j}):
                    accepted.add(j)
                pending.remove(j)
            window = path[selected][-20:]
            span = headers[selected]["timestamp_ns"] - headers[window[0]]["timestamp_ns"]
            mean = span // (len(window) - 1) if len(window) > 1 else s.TICK
            bits = s.retarget(headers[selected]["difficulty"], mean, 8)["next_bits"]
            claim = s.claim(binding, i)
            h = dict(genesis, parents=sorted(ids[j] for j in group), height=height,
                     timestamp_ns=time, difficulty=bits, blue_score=len(accepted),
                     merkle_root=s.witness_root([claim["txid"]]))
            pre = s.canonical_header(h, chain, False)
            for nonce in range(4096):
                if int.from_bytes(s.digest(matrix, pre, nonce), "big") <= s.target(bits):
                    break
            else:
                raise ValueError("fixture proof budget exhausted")
            h["nonce"] = nonce
            ids.append(s.sha(s.canonical_header(h, chain, True)).hex())
            blocks.append(dict(chain_id=chain, hash=ids[i], header=h, transactions=[claim]))
            headers.append(h)
            layer.append(i)
            parents.append(group)
            path.append(path[selected] + [i])
            past.append(ancestors | {i})
            blue.append(accepted | {i})
            work.append(sum(s.credit(headers[j]["difficulty"], 64) for j in blue[i] - {0}))
        previous = layer

    if len(previous) != 1 or len(past[-1]) != len(ids):
        raise ValueError("incomplete DAG")
    rows = []
    order = s.order_digest(chain, ids, path[-1], parents, past, blue[-1], rows=rows)
    count = len(blocks)
    score = len(blue[-1]) - 1
    return dict(blocks=blocks, order=order, red=[name for _, name, role in rows if role == "MergeRed"],
                score=score, issued=[early_supply(count), early_supply(score)],
                blue_work=str(work[-1]))


def generate():
    fixture = json.loads(FIXTURE.read_text(encoding="utf-8"))
    matrix = s.chain_matrix(fixture["chain"])
    cases = []
    transcript = hashlib.sha256()
    for width in range(1, 32):
        case = replay(fixture, matrix, [width, 1], set())
        ordered = sorted(case["blocks"], key=lambda b: (b["header"]["height"], b["hash"]))
        if width == 5 and ordered != fixture["base"]:
            raise ValueError("atomic fork changed")
        row = [width, len(case["red"]), width + 1, case["score"], *case["issued"],
               case["blocks"][-1]["hash"]]
        transcript.update((",".join(map(str, row)) + "\n").encode())
        cases.append(case)
    if transcript.hexdigest() != WIDTH_DIGEST:
        raise ValueError("width transcript changed")

    # A separated layer extends four individual lanes. Otherwise every child
    # references the whole preceding layer. Only the edges change between DAGs.
    schedule = None
    for separate in (set(), {2}, {3}, {2, 3}):
        case = replay(fixture, matrix, [4, 4, 4, 2] + [1] * 18, separate)
        current = [(b["header"]["timestamp_ns"], b["header"]["difficulty"]) for b in case["blocks"]]
        if schedule is None:
            schedule = current
        if current != schedule or len(set(bits for _, bits in current)) < 2:
            raise ValueError("expected identical, nonconstant D=8 target schedules")
        total = sum(s.credit(bits, 64) for _, bits in current)
        print(f'layers={sorted(separate)} total_q64={total} blue_q64={case["blue_work"]} '
              f'reds={len(case["red"])} score={case["score"]} issued={case["issued"]}')
        cases.append(case)
    return cases


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("usage: pulsehash_d8_red_clocks.py EXCHANGE.json")
    cases = generate()
    with Path(sys.argv[1]).open("x", encoding="utf-8") as file:
        json.dump(cases, file, separators=(",", ":"), sort_keys=True)

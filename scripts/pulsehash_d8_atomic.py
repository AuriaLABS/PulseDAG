"""Independent pins for the disposable D=8 zero-issuance writer race."""
import hashlib
import json
import sys

import pulsehash_mixed_study as study
from pulsehash_rocksdb_accounting import early_supply

FIXTURE = study.FIXTURES / "pulsehash_v1_1_atomic_d8.json"


def vector():
    # Keep this pre-maturity experiment separate from the funded D=8 pins.
    genesis = study.genesis(study.START)
    config = study.sha(study.configuration(64, genesis["state_root"], 8))
    label = "d8-atomic-study"
    recipe = study.canonical_header(genesis, label, True)
    chain = study.commitment(label, study.algorithm_digest(False), config, recipe)
    root = study.sha(study.canonical_header(genesis, chain, True)).hex()
    binding = study.lp(chain.encode()) + bytes.fromhex(root)
    matrix = study.chain_matrix(chain)

    def mine(parents, height, blue_score, slot, first_nonce=0):
        tx = study.claim(binding, slot)
        header = dict(genesis, parents=sorted(parents), height=height, blue_score=blue_score,
                      timestamp_ns=study.START + height * study.TICK,
                      merkle_root=study.witness_root([tx["txid"]]))
        # Every selected-parent interval is exactly 500 ms, so the target is constant.
        preimage = study.canonical_header(header, chain, False)
        for nonce in range(first_nonce, 4096):
            digest = study.digest(matrix, preimage, nonce)
            if int.from_bytes(digest, "big") <= study.target(header["difficulty"]):
                header["nonce"] = nonce
                block_id = study.sha(study.canonical_header(header, chain, True)).hex()
                return dict(chain_id=chain, hash=block_id, header=header, transactions=[tx])
        raise ValueError("nonce budget exhausted")

    # Five equal-work siblings. The lowest hash wins the tie. K=3 admits
    # the next three, leaving the largest hash red. Both successors solve
    # the same retained job and therefore carry the same claim ID.
    siblings = sorted((mine([root], 1, 1, n) for n in range(1, 6)), key=lambda b: b["hash"])
    join = mine([b["hash"] for b in siblings], 2, 5, 6)
    base = siblings + [join]
    first = mine([join["hash"]], 3, 6, 7)
    second = mine([join["hash"]], 3, 6, 7, first["header"]["nonce"] + 1)

    def pin(blocks, generation):
        ids = [root] + [b["hash"] for b in blocks]
        spine = [0, 1, 6] + ([7] if generation == 2 else [])
        parents = [[]] + [[0] for _ in siblings] + [list(range(1, 6))]
        if generation == 2:
            parents.append([6])
        past = []
        for i, group in enumerate(parents):
            past.append({i}.union(*(past[j] for j in group)))
        blue = set(range(len(ids))) - {5}
        order = study.order_digest(chain, ids, spine, parents, past, blue)
        data = (b"PulseDAG/PulseHash-D8/history-study/v1\0" + study.lp(chain.encode())
                + root.encode() + study.le(generation) + ids[-1].encode()
                + len(blocks).to_bytes(4, "little") + "".join(sorted(ids[1:])).encode())
        return dict(generation=generation, tip=ids[-1], commitment=hashlib.sha3_256(data).hexdigest(),
                    order=order, utxo=genesis["state_root"], score=len(blue) - 1,
                    supply=early_supply(len(blue) - 1))

    return dict(chain=chain, root=root, genesis=genesis, base=base, successors=[first, second],
                pins=[pin(base, 1), pin(base + [first], 2), pin(base + [second], 2)])


if __name__ == "__main__":
    data = json.dumps(vector(), indent=2) + "\n"
    if sys.argv[1:] == ["--emit"]:
        sys.stdout.write(data)
    elif sys.argv[1:] or data != FIXTURE.read_text(encoding="utf-8"):
        raise ValueError("D=8 atomic fixture differs from independent replay")
    else:
        print("PASS D8 five siblings, one red, two valid solutions and independent recovery pins")

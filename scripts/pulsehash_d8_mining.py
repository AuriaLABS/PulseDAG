"""Independent pins for the disposable D=8 mining and restart checks.

On the chain of the first history in pulsehash_v1_1_mixed_d8.json: a parent, its child, a
sibling of the parent and a merge of both. Run --emit to print the fixture.
"""
import hashlib
import json
import sys

import pulsehash_mixed_study as s
from native_v3_kheavyhash_oracle import kheavy_stages

FIXTURE = s.FIXTURES / "pulsehash_v1_1_mining_merge_d8.json"


def vector():
    pins = json.loads(s.D8_FIXTURE.read_text(encoding="utf-8"))[0]
    chain, root = pins["chain"], pins["genesis"]
    binding = s.lp(chain.encode()) + bytes.fromhex(root)
    matrix = s.chain_matrix(chain)
    balance = s.state(pins["address"], s.FUNDING, 100, 0)

    def header(parents, height, score, half_ticks, merkle, bits):
        return dict(version=3, parents=sorted(parents), timestamp_ns=s.START + half_ticks * s.TICK // 4,
                    difficulty=bits, nonce=0, merkle_root=merkle, state_root=balance,
                    blue_score=score, height=height)

    def name(h):
        return s.sha(s.canonical_header(h, chain, True)).hex()

    def works(h, nonce):
        digest = s.digest(matrix, s.canonical_header(h, chain, False), nonce)
        return int.from_bytes(digest, "big") <= s.target(h["difficulty"])

    def works_kheavy(h, nonce):
        proof = kheavy_stages(s.canonical_header(h, chain, False), nonce)["kheavyhash"]
        return int(proof, 16) <= s.target(h["difficulty"])

    def claim_root(slot):
        return s.witness_root([s.claim(binding, slot)["txid"]])

    first, second = pins["bits"][:2]
    # Nonce 1 of the parent is a proof for KHeavyHash and not for PulseHash.
    parent = next(h for h in (header([root], 1, 1, 2, claim_root(slot), first) for slot in range(1, 1024))
                  if works(h, 0) and not works(h, 1) and works_kheavy(h, 1))
    parent_id = name(parent)
    # Equal work, score and height: the lower ID keeps the parent selected.
    sibling = header([root], 1, 1, 1, "dd" * 32, first)
    sibling = next(h for h in (dict(sibling, nonce=n) for n in range(1024))
                   if works(h, h["nonce"]) and name(h) > parent_id)
    # The child is solved by nonce 1, but not by 0 or 3. A template never solves itself.
    for slot in range(2, 1024):
        child = header([parent_id], 2, 2, 4, claim_root(slot), second)
        merge = header([parent_id, name(sibling)], 2, 3, 4, claim_root(slot), second)
        if [works(child, n) for n in (0, 1, 3)] == [False, True, False] and not works(merge, 0):
            break
    else:
        raise ValueError("claim budget exhausted")
    solved = next(dict(merge, nonce=n) for n in range(1024) if works(merge, n))

    def commitment(generation, tip, blocks):
        data = (b"PulseDAG/PulseHash-D8/history-study/v1\0" + s.lp(chain.encode()) + root.encode()
                + s.le(generation) + tip.encode() + len(blocks).to_bytes(4, "little")
                + "".join(sorted(blocks)).encode())
        return hashlib.sha3_256(data).hexdigest()

    both = [parent_id, name(sibling)]
    return dict(
        genesis=s.genesis(s.START),
        parent_id=parent_id, parent=parent,
        child_id=name(dict(child, nonce=1)), child=child,
        sibling_id=name(sibling), sibling=sibling,
        merge_id=name(solved), merge_nonce=solved["nonce"], merge=merge,
        parents_history_commitment=commitment(4, parent_id, both),
        parents_next_generation_commitment=commitment(5, parent_id, both),
        merge_history_commitment=commitment(5, name(solved), both + [name(solved)]))


if __name__ == "__main__":
    data = json.dumps(vector(), indent=2) + "\n"
    if sys.argv[1:] == ["--emit"]:
        sys.stdout.write(data)
    elif sys.argv[1:] or data != FIXTURE.read_text(encoding="utf-8"):
        raise ValueError("D=8 mining fixture differs from independent replay")
    else:
        print("PASS D8 two blocks, sibling, merge and three history commitments")

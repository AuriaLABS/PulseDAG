"""Reproduce the offline K=32 anticone boundary with real D=8 header proofs."""
import hashlib
import json
import sys

import pulsehash_mixed_study as s

PINS = s.FIXTURES / "pulsehash_v1_1_k32_d8.json"
K = 32
MAX_PARENTS = 8
CASES = ((2, 31), (2, 32), (2, 33), (8, 5))


def profile():
    # Separate from both the K=3 study and any eventual network identity.
    genesis = s.genesis(s.START)
    config = (b"PulseDAG/PulseHash/k-boundary/v1" + s.config_bytes(K)
              + s.sha(s.D8_RULES.read_bytes().replace(b"\r\n", b"\n"))
              + bytes([64, MAX_PARENTS]))
    label = "study-testnet"
    recipe = s.canonical_header(genesis, label, True)
    chain = s.commitment(label, s.algorithm_digest(False), s.sha(config), recipe)
    root = s.sha(s.canonical_header(genesis, chain, True)).hex()
    return chain, root, s.chain_matrix(chain)


def fork(chain, root, matrix, width, depth):
    if not 2 <= width <= MAX_PARENTS or width * depth + 2 > 128 or depth < 1:
        raise ValueError("outside the bounded fork study")
    ids, parents, past = [root], [[]], [{0}]
    transcript = hashlib.sha256()
    bits = s.genesis(s.START)["difficulty"]
    if s.retarget(bits, s.TICK, 8)["next_bits"] != bits:
        raise ValueError("constant-interval target changed")

    def add(group, lane, height, score):
        # The Merkle field distinguishes arms. This is a header-only corpus.
        h = dict(s.genesis(s.START + height * s.TICK), height=height, blue_score=score,
                 parents=sorted(ids[p] for p in group), merkle_root=(bytes([lane]) * 32).hex())
        preimage = s.canonical_header(h, chain, False)
        for nonce in range(1024):
            digest = s.digest(matrix, preimage, nonce)
            if int.from_bytes(digest, "big") <= s.target(bits):
                h["nonce"] = nonce
                block = s.sha(s.canonical_header(h, chain, True))
                transcript.update(block + digest)
                index = len(ids)
                ids.append(block.hex())
                parents.append(group)
                past.append({index}.union(*(past[p] for p in group)))
                return index
        raise ValueError("nonce budget exhausted")

    arms = []
    for lane in range(1, width + 1):
        arm = []
        for height in range(1, depth + 1):
            arm.append(add([arm[-1] if arm else 0], lane, height, height))
        arms.append(arm)

    # Equal work, score and height. A ready arm outranks any untouched
    # arm after its first header, so each arm is consumed in one run.
    chosen = min(arms, key=lambda a: ids[a[-1]])
    others = sorted((a for a in arms if a != chosen), key=lambda a: ids[a[0]])
    # Disjoint equal-length chains: a blue in a group of m complete arms
    # sees (m-1)*depth incomparable blues. A further arm fits iff m*depth <= K.
    blue_arms = min(width, K // depth + 1)
    blue = set(chosen).union(*others[:blue_arms - 1])
    score = 1 + len(blue)
    join = add([a[-1] for a in arms], 0, depth + 1, score)
    order = s.order_digest(chain, ids, [0, *chosen, join], parents, past, blue)
    return dict(width=width, depth=depth, selected=ids[chosen[-1]], tip=ids[join],
                blue_merges=len(blue) - depth, red_merges=width * depth - len(blue),
                score=score, work=str(score * s.credit(bits, 64)), order=order,
                transcript=transcript.hexdigest())


def vectors():
    chain, root, matrix = profile()
    return dict(chain=chain, genesis=root, cases=[
        fork(chain, root, matrix, width, depth) for width, depth in CASES
    ])


if __name__ == "__main__":
    data = json.dumps(vectors(), indent=2) + "\n"
    if sys.argv[1:] == ["--emit"]:
        sys.stdout.write(data)
    elif sys.argv[1:] or data != PINS.read_text(encoding="utf-8"):
        raise ValueError("K=32 header vector mismatch")
    else:
        print("PASS PulseHash D=8 Q64 K=32 at depths 31/32/33 and an eight-parent join")

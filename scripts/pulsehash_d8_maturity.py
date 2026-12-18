"""Recompute the bounded D=8 fork and both fixed-cadence maturity transcripts."""
import hashlib
import json
import struct
import sys
import tempfile
from pathlib import Path

import native_v3_gd08_utxo_accounting_oracle as oracle
import pulsehash_mixed_study as s

PINS = s.FIXTURES / "pulsehash_v1_1_maturity_d8.json"


def supply(score):
    # The first six-hour quantum has 43,200 half-second positions.
    if not 0 <= score <= 7202:
        raise ValueError("outside the first two maturities")
    unit = 1 << 64
    step = unit - 18_443_825_056_137_834_748
    span = unit - 9_223_372_036_854_774_856
    return (50_000_000_000_000_000 * step // span) * score // 43_200


def build(owner, *, keys=None, spend=None):
    genesis = s.genesis(s.START)
    config = s.sha(s.configuration(64, genesis["state_root"], 8))
    label = "d8-maturity-study"
    recipe = s.canonical_header(genesis, label, True)
    chain = s.commitment(label, s.algorithm_digest(False), config, recipe)
    root = s.sha(s.canonical_header(genesis, chain, True)).hex()
    binding = s.lp(chain.encode()) + bytes.fromhex(root)
    matrix = s.chain_matrix(chain)
    bits = genesis["difficulty"]
    if s.retarget(bits, s.TICK, 8)["next_bits"] != bits:
        raise ValueError("constant-interval target changed")
    target = s.target(bits)
    empty = oracle.state_root({})
    address = s.address(owner)

    def mine(parents, height, blue, slot, state=empty, witness=None):
        record = struct.pack("<IHHB", 3, 0, 1, 1) + owner + bytes(16) + s.le(slot)
        claim = s.sha(s.lp(b"PulseDAG:reward-claim:v3:bin1") + binding + record).hex()
        merkle = s.witness_root([claim, witness] if witness else [claim])
        h = dict(genesis, parents=sorted(parents), height=height, blue_score=blue,
                 timestamp_ns=s.START + height * s.TICK, merkle_root=merkle, state_root=state)
        pre = s.canonical_header(h, chain, False)
        for nonce in range(4096):
            if int.from_bytes(s.digest(matrix, pre, nonce), "big") <= target:
                h["nonce"] = nonce
                return s.sha(s.canonical_header(h, chain, True)).hex(), claim
        raise ValueError("no valid D=8 proof in fixture budget")

    siblings = sorted(mine([root], 1, 1, i) for i in range(1, 6))
    # Equal work and K=3. Selected parent first, then three blues and one red.
    join, _ = mine([block for block, _ in siblings], 2, 5, 6)
    rewards = []
    for score, (block, claim) in enumerate(siblings[:2], 1):
        fields = ("PulseDAG:reward-settlement-outpoint:v3", chain, block, claim)
        txid = s.sha(b"".join(oracle.lp(field) for field in fields)).hex()
        rewards.append(oracle.row(txid, 0, address, supply(score) - supply(score - 1), True, 1))
    first, second = rewards
    if keys is not None:
        spend, _ = s.signed_spend(keys, binding, first["txid"], 8801, first["amount"] - 1, owner)
    if not spend or len(spend) != 2:
        raise ValueError("expected txid and witness ID")

    def replay(initial):
        tip = join
        view = {}
        digest = hashlib.sha256()
        edges = []
        for score in range(initial + 1, 7203):
            offset = score - initial
            height = offset + 2
            witness = None
            if score == 7201:
                view[(first["txid"], 0)] = first
            if score == 7202:
                del view[(first["txid"], 0)]
                view[(spend[0], 0)] = oracle.row(spend[0], 0, address, first["amount"] - 1, False, height)
                view[(second["txid"], 0)] = second
                witness = spend[1]
            state = oracle.state_root(view) if view else empty
            tip, _ = mine([tip], height, offset + 5, offset + 6, state, witness)
            digest.update(bytes.fromhex(tip))
            if score >= 7200:
                balance = sum(coin["amount"] for coin in view.values())
                fees = int(score == 7202)
                eligible = supply(score - 7200)
                if balance + fees != eligible:
                    raise ValueError("settlement conservation")
                edges.append(dict(score=score, height=height, tip=tip, root=state, issued=supply(score),
                                  reserved=supply(score) - eligible + fees, balance=balance, fees=fees))
        return dict(edges=edges, transcript=digest.hexdigest())

    return dict(chain=chain, genesis=root, start=s.START, owner=owner.hex(), address=address,
                join=join, spend=spend, all_envelopes=replay(6), eligible_only=replay(5))


def generate():
    # Fixed, public test seeds. OpenSSL 3.5+ is needed only for regeneration.
    with tempfile.TemporaryDirectory() as tmp:
        keys = s.keypair(Path(tmp), 17, 17 ^ 0x5A)
        ed, ml = keys[0]
        owner = hashlib.sha3_256(b"PulseDAG:pq-address:v1" + s.lp(ed) + s.lp(ml)).digest()
        return build(owner, keys=keys)


if __name__ == "__main__":
    if sys.argv[1:] == ["--emit"]:
        print(json.dumps(generate(), indent=2))
    elif not sys.argv[1:]:
        pins = json.loads(PINS.read_text(encoding="utf-8"))
        recomputed = build(bytes.fromhex(pins["owner"]), spend=pins["spend"])
        if json.dumps(pins, sort_keys=True) != json.dumps(recomputed, sort_keys=True):
            raise ValueError("D=8 first maturity replay mismatch")
        print("PASS D8 maturity both clocks and six boundary states")
    else:
        raise SystemExit("use --emit to regenerate or no arguments to compare")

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
SIBLINGS = s.FIXTURES / "pulsehash_v1_1_maturity_siblings_d8.json"


def supply(score):
    # The first six-hour quantum has 43,200 half-second positions.
    if not 0 <= score <= 7202:
        raise ValueError("outside the first two maturities")
    unit = 1 << 64
    step = unit - 18_443_825_056_137_834_748
    span = unit - 9_223_372_036_854_774_856
    return (50_000_000_000_000_000 * step // span) * score // 43_200


def unpack(value, sizes):
    parts = value.split(":")
    if len(parts) != 3 or parts[0] != "pqc1":
        raise ValueError("expected a hybrid envelope")
    raw = [bytes.fromhex(part) for part in parts[1:]]
    if [len(part) for part in raw] != sizes or value != s.envelope(raw):
        raise ValueError("noncanonical hybrid envelope")
    return raw


def check_exchange_spend(tx, owner, binding, first, spend):
    # Re-encode the transaction using the pinned witness bytes. The Rust
    # evaluator independently verifies both signatures on the derived input.
    item = tx["inputs"][0]
    public = unpack(item["public_key"], [32, 1952])
    signatures = unpack(item["signature"], [64, 3309])
    if hashlib.sha3_256(b"PulseDAG:pq-address:v1" + b"".join(map(s.lp, public))).digest() != owner:
        raise ValueError("wrong maturity owner")
    wire = (public, lambda _: signatures)
    ids, expected = s.signed_spend(wire, binding, first["txid"], 8801, first["amount"] - 1, owner)
    if ids != spend or json.dumps(tx, sort_keys=True) != json.dumps(expected, sort_keys=True):
        raise ValueError("maturity transaction or witness mismatch")


def build(owner, *, keys=None, spend=None, export=None):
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

    # The optional storage exchange records complete bodies for one clock.
    capture = export is not None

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
                block = s.sha(s.canonical_header(h, chain, True)).hex()
                if capture:
                    output = {"address": address, "amount": 0}
                    reward = dict(txid=claim, version=3, inputs=[], outputs=[output], fee=0, nonce=slot)
                    body = [reward]
                    if witness:
                        body.append(export["tx"])
                    export["blocks"].append(dict(chain_id=chain, hash=block, header=h, transactions=body))
                return block, claim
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
        spend, tx = s.signed_spend(keys, binding, first["txid"], 8801, first["amount"] - 1, owner)
        if export is not None:
            export["tx"] = tx
    if not spend or len(spend) != 2:
        raise ValueError("expected txid and witness ID")

    if export is not None:
        check_exchange_spend(export["tx"], owner, binding, first, spend)

    def replay(initial):
        nonlocal capture
        capture = export is not None and initial == 5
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


def terminal_siblings(blocks, pins):
    """Mine claim-only children on either side of the signed child's ID."""
    chain = pins["chain"]
    signed = blocks[-1]
    claim = signed["transactions"][0]
    coins = {}
    # The first two rewards are still unspent on the alternative branch.
    ordered = sorted(blocks[:5], key=lambda block: block["hash"])
    for score, block in enumerate(ordered[:2], 1):
        tx = block["transactions"][0]
        fields = ("PulseDAG:reward-settlement-outpoint:v3", chain, block["hash"], tx["txid"])
        txid = s.sha(b"".join(oracle.lp(field) for field in fields)).hex()
        coins[txid, 0] = oracle.row(txid, 0, tx["outputs"][0]["address"],
                                    supply(score) - supply(score - 1), True, 1)
    root = oracle.state_root(coins)
    balance = sum(coin["amount"] for coin in coins.values())
    edge = pins["eligible_only"]["edges"][-1]
    if balance != edge["balance"] + 1 or root == edge["root"]:
        raise ValueError("unexpected claim-only state")
    matrix = s.chain_matrix(chain)
    merkle = s.witness_root([claim["txid"]])

    def solve(state, accept):
        header = dict(signed["header"], state_root=state, merkle_root=merkle)
        pre = s.canonical_header(header, chain, False)
        for nonce in range(4096):
            proof = s.digest(matrix, pre, nonce)
            if int.from_bytes(proof, "big") > s.target(header["difficulty"]):
                continue
            header["nonce"] = nonce
            block = s.sha(s.canonical_header(header, chain, True)).hex()
            if accept(block):
                return dict(nonce=nonce, hash=block, state_root=state)
        raise ValueError("no sibling in fixture budget")

    # The negative control has valid work and wins the ID tie, but commits
    # the signed spend's root in a body that contains no spend.
    lower = solve(root, lambda block: block < signed["hash"])
    return dict(parent=blocks[-2]["hash"], signed=signed["hash"], merkle_root=merkle,
                balance=balance, reserved=supply(7202) - balance, fees=0,
                lower=lower, higher=solve(root, lambda block: block > signed["hash"]),
                wrong_root=solve(edge["root"], lambda block: block < lower["hash"]))


def generate(export=None):
    # Fixed, public test seeds. OpenSSL 3.5+ is needed only for regeneration.
    with tempfile.TemporaryDirectory() as tmp:
        keys = s.keypair(Path(tmp), 17, 17 ^ 0x5A)
        ed, ml = keys[0]
        owner = hashlib.sha3_256(b"PulseDAG:pq-address:v1" + s.lp(ed) + s.lp(ml)).digest()
        return build(owner, keys=keys, export=export)


if __name__ == "__main__":
    if sys.argv[1:] == ["--emit"]:
        print(json.dumps(generate(), indent=2))
    elif sys.argv[1:] == ["--emit-spend"]:
        exchange = {"blocks": []}
        if generate(exchange) != json.loads(PINS.read_text(encoding="utf-8")):
            raise ValueError("unexpected signed spend or transcript")
        print(json.dumps(exchange["tx"], indent=2))
    elif not sys.argv[1:] or sys.argv[1:] == ["--emit-siblings"] or (
            len(sys.argv) == 3 and sys.argv[1] == "--exchange"):
        pins = json.loads(PINS.read_text(encoding="utf-8"))
        exchange = None
        if sys.argv[1:]:
            path = s.FIXTURES / "pulsehash_v1_1_maturity_spend_d8.json"
            exchange = dict(tx=json.loads(path.read_text(encoding="utf-8")), blocks=[])
        recomputed = build(bytes.fromhex(pins["owner"]), spend=pins["spend"], export=exchange)
        if json.dumps(pins, sort_keys=True) != json.dumps(recomputed, sort_keys=True):
            raise ValueError("D=8 first maturity replay mismatch")
        if exchange is not None:
            blocks = exchange["blocks"]
            if len(blocks) != 7203 or blocks[5]["hash"] != pins["join"]:
                raise ValueError("expected six fork blocks and 7197 selected children")
            if [b["hash"] for b in blocks[-3:]] != [e["tip"] for e in pins["eligible_only"]["edges"]]:
                raise ValueError("maturity exchange tips")
            siblings = json.dumps(terminal_siblings(blocks, pins), indent=2) + "\n"
            if sys.argv[1:] == ["--emit-siblings"]:
                sys.stdout.write(siblings)
                sys.exit(0)
            if siblings != SIBLINGS.read_text(encoding="utf-8"):
                raise ValueError("D=8 sibling commitments differ from replay")
            with Path(sys.argv[2]).open("x", encoding="utf-8") as file:
                json.dump(blocks, file, separators=(",", ":"))
        print("PASS D8 maturity both clocks and six boundary states")
    else:
        raise SystemExit("use --emit, --emit-spend, --emit-siblings, --exchange FILE or no arguments")

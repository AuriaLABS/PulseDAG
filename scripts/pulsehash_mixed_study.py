#!/usr/bin/env python3
"""Independent offline fork and checkpoint pins. --emit uses OpenSSL 3.5 test keys."""
import hashlib
import json
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

from native_v3_header_hash_oracle import canonical_material as canonical_header
from pulsehash_fork_study import START, TICK, algorithm_digest, credit, shake24
from pulsehash_identity_study import FIXTURES, commitment, config_bytes, genesis, lp
from pulsehash_pq13_study import retarget, target
from pulsehash_v1_1_oracle import chain_matrix, digest

FIXTURE = FIXTURES / "pulsehash_v1_1_mixed.json"
RULES = FIXTURES / "pulsehash_v1_1_work_profile.txt"
K = 3
SPENDS = (10, 17, 32)
FUNDING = "aa" * 32
D8_RULES = FIXTURES / "pulsehash_v1_1_work_profile_d8.txt"
D8_FIXTURE = FIXTURES / "pulsehash_v1_1_mixed_d8.json"
CONFIG = b"PulseDAG/PulseHash/fork-config/v2"


def sha(data):
    return hashlib.sha256(data).digest()


def le(n):
    return struct.pack("<Q", n)


def address(raw):
    # Bech32m, pulseq, witness-style version 0.
    alphabet = "qpzry9x8gf2tvdw0s3jn54khce6mua7l"
    gen = (0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3)
    hrp = b"pulseq"
    prefix = [c >> 5 for c in hrp] + [0] + [c & 31 for c in hrp]
    value = int.from_bytes(raw, "big") << 4
    words = [0] + [(value >> (5*i)) & 31 for i in reversed(range(52))]
    check = 1
    for v in prefix + words + [0]*6:
        top = check >> 25
        check = ((check & 0x1ffffff) << 5) ^ v
        for i, g in enumerate(gen):
            if (top >> i) & 1:
                check ^= g
    check ^= 0x2bc830a3
    words += [(check >> (5*i)) & 31 for i in reversed(range(6))]
    return "pulseq1" + "".join(alphabet[i] for i in words)


def state(owner, txid, amount, height):
    entry = lp(txid.encode()) + bytes(4) + lp(owner.encode()) + le(amount) + b"\0" + le(height)
    return sha(lp(b"PulseDAG:utxo-state-root:v1") + le(1) + entry).hex()


def configuration(p, opening, divisor=2):
    if type(p) is not int or p not in (0, 64):
        raise ValueError("unsupported precision")
    if divisor not in (2, 8):
        raise ValueError("unsupported identity divisor")
    profile = D8_RULES if divisor == 8 else RULES
    rules = sha(profile.read_bytes().replace(b"\r\n", b"\n"))
    return CONFIG + config_bytes(K) + rules + bytes([p]) + bytes.fromhex(opening)


def keypair(directory, ed, pq, *, test_entropy=None):
    # Deliberately public, deterministic test seeds. Never load a user's keys.
    def openssl(*args):
        return subprocess.check_output(["openssl", *args])

    keys = [directory / f"ed{ed}.der", directory / f"pq{pq}.der"]
    keys[0].write_bytes(bytes.fromhex("302e020100300506032b657004220420") + bytes([ed])*32)
    keys[1].write_bytes(openssl("genpkey", "-algorithm", "ML-DSA-65", "-outform", "DER",
                                "-pkeyopt", "hexseed:" + (bytes([pq])*32).hex()))
    pub = [openssl("pkey", "-in", k, "-inform", "DER", "-pubout", "-outform", "DER")[-n:]
           for k, n in zip(keys, (32, 1952))]

    def sign(message):
        path = directory / "message"
        path.write_bytes(message)
        args = ["pkeyutl", "-sign", "-rawin", "-in", path, "-keyform", "DER", "-inkey"]
        mode = "deterministic:1" if test_entropy is None else "hextest-entropy:" + test_entropy.hex()
        pair = [openssl(*args, keys[0]), openssl(*args, keys[1], "-pkeyopt", mode)]
        if list(map(len, pair)) != [64, 3309]:
            raise ValueError("unexpected signature sizes")
        return pair

    return pub, sign


def envelope(pair):
    return "pqc1:" + ":".join(v.hex() for v in pair)


def signed_spend(keys, binding, prev, nonce, amount, owner):
    public, sign = keys
    prefix = struct.pack("<IH", 3, 1) + bytes.fromhex(prev) + bytes(4) + b"\x01" + b"".join(public)
    suffix = struct.pack("<HB", 1, 1) + owner + le(amount) + le(1) + le(nonce)
    unsigned = lp(b"PulseDAG:unsigned-tx:v3:bin1") + binding + prefix + suffix
    message = lp(b"PulseDAG:tx-sig:v3:bin1:sha3-512") + hashlib.sha3_512(unsigned).digest()
    signatures = sign(message)
    wire = prefix + b"".join(signatures) + suffix
    txid = sha(unsigned).hex()
    witness = sha(lp(b"PulseDAG:tx:v3:bin1") + binding + wire).hex()
    item = dict(previous_output=dict(txid=prev, index=0), public_key=envelope(public),
                signature=envelope(signatures))
    tx = dict(txid=txid, version=3, inputs=[item], outputs=[dict(address=address(owner), amount=amount)],
              fee=1, nonce=nonce)
    return [txid, witness], tx


def claim(binding, nonce):
    recipient = bytes([0x55])*32
    record = struct.pack("<IHHB", 3, 0, 1, 1) + recipient + bytes(16) + le(nonce)
    txid = sha(lp(b"PulseDAG:reward-claim:v3:bin1") + binding + record).hex()
    return dict(txid=txid, version=3, inputs=[], outputs=[dict(address=address(recipient), amount=0)],
                fee=0, nonce=nonce)


def witness_root(ids):
    leaves = [sha(b"PulseDAG:merkle-leaf:v1" + bytes.fromhex(v)) for v in ids]
    if not 1 <= len(leaves) <= 2:
        raise ValueError("unexpected body shape")
    inner = leaves[0] if len(leaves) == 1 else sha(b"PulseDAG:merkle-node:v1" + b"".join(leaves))
    return sha(b"PulseDAG:UNAPPROVED:native-hybrid-witness-root:v1" + le(len(ids))
               + inner.hex().encode()).hex()


def order_digest(chain, ids, spine, parents, past, blue, *, rows=None):
    # Infer sides from first inclusion in a spine ancestor set, independently
    # of the Rust bridge's per-merge role lists.
    remaining = set(past[spine[-1]])
    slots = {}
    for j in remaining:
        anchor = next(a for a, v in enumerate(spine) if j in past[v])
        role = 2 if j in spine else (0 if j in blue else 1)
        slots[j] = (anchor, role, ids[j])
    stream = hashlib.sha256(b"PulseDAG:UNAPPROVED:GD08:authenticated-order-kernel:v1")
    stream.update(le(len(chain)) + chain.encode() + le(len(spine)))
    while remaining:
        ready = [j for j in remaining if not remaining.intersection(parents[j])]
        j = min(ready, key=slots.get)
        anchor, role, name = slots[j]
        stream.update(le(len(name)) + name.encode() + le(anchor) + bytes([role]))
        if rows is not None and j != 0:
            rows.append((j, name, ("MergeBlue", "MergeRed", "Selected")[role]))
        remaining.remove(j)
    return stream.hexdigest()


def signer_pin(keys, chain, root, tip, snapshot, order, header):
    public, sign = keys
    domain = b"PulseDAG:checkpoint:native-v3:hybrid:v1"
    hashes = (root, tip, tip, snapshot, order, header["state_root"])
    msg = le(len(domain)) + domain + le(len(chain)) + chain.encode()
    msg += b"".join(bytes.fromhex(h) for h in hashes)
    msg += le(header["height"]) + le(header["blue_score"]) + le(1) + b"\x01" + b"".join(public)
    return sha(b"".join(sign(msg))).hex()


def layout(i):
    # Indices identify construction order only. Timestamp units are 250 ms.
    front = [([0], 1), ([1], 2), ([0], 2), ([3], 4), ([2, 4], 6),
             ([2], 3), ([6], 4), ([0], 3), ([5, 7, 8], 10)]
    return front[i-1] if i <= len(front) else ([i-1], 2*(i-4))


def run(control, p, keys=None, pins=None, conflict=False, divisor=2, *, orders=None):
    if keys:
        public, _ = keys[0]
        owner = hashlib.sha3_256(b"PulseDAG:pq-address:v1" + lp(public[0]) + lp(public[1])).digest()
        account = address(owner)
    else:
        account = pins["address"]
    value, prev = 100, FUNDING
    balance = state(account, prev, value, 0)
    config = sha(configuration(p, balance, divisor))
    label = "study-testnet"
    initial = genesis(START)
    chain = commitment(label, algorithm_digest(control), config, canonical_header(initial, label, True))
    root = sha(canonical_header(initial, chain, True)).hex()
    binding = lp(chain.encode()) + bytes.fromhex(root)
    matrix = None if control else chain_matrix(chain)
    ids, headers, paths, ancestors, blues = [root], [initial], [[0]], [{0}], [{0}]
    work, parent_sets, blocks, spends = [0], [[]], [], []
    transcript = hashlib.sha256()

    def priority(j):
        return -work[j], -len(blues[j]), -headers[j]["height"], ids[j]

    def incomparables(j, group):
        return {k for k in group if j not in ancestors[k] and k not in ancestors[j]}

    for i in range(1, 33):
        parents, time = layout(i)
        selected = min(parents, key=priority)
        past = set.union(*(ancestors[k] for k in parents))
        pending = past - ancestors[selected]
        accepted = blues[selected].copy()
        added, reds = [], []
        while pending:
            ready = [k for k in pending if not pending.intersection(parent_sets[k])]
            j = min(ready, key=priority)
            trial = accepted | {j}
            # Recount every pair from scratch, independently of native incremental counters.
            counts = {k: len(incomparables(k, trial)) for k in trial}
            if max(counts.values()) <= K:
                accepted = trial
                added.append(j)
            else:
                reds.append(j)
            if i == 9 and j == 7 and (counts[j] != K or counts[3] != K+1 or counts[4] != K+1):
                raise ValueError("missing prior-blue saturation boundary")
            if i == 9 and j == 8 and counts[j] <= K:
                raise ValueError("missing candidate anticone boundary")
            pending.remove(j)
        if i == 9 and (selected, added, reds) != (5, [6], [7, 8]):
            raise ValueError("unexpected mixed merge")
        window = paths[selected][-20:]
        delta = headers[selected]["timestamp_ns"] - headers[window[0]]["timestamp_ns"]
        mean = delta // (len(window)-1) if len(window) > 1 else TICK
        bits = retarget(headers[selected]["difficulty"], mean, divisor)["next_bits"]
        height = max(headers[j]["height"] for j in parents) + 1
        txs = [claim(binding, i)]
        witnesses = [txs[0]["txid"]]
        if conflict:
            # Branch-local state before merging. Slot 5 wins in GD-08 order.
            if i == 6:
                winner = (value, prev, balance)
            if i in (6, 8):
                value, prev, balance = 100, FUNDING, state(account, FUNDING, 100, 0)
            if i == 9:
                value, prev, balance = winner
        if i in ((5, 6, 7, 17, 32) if conflict else SPENDS):
            value -= 1
            if keys:
                pair, tx = signed_spend(keys[0], binding, prev, i, value, owner)
                txs.append(tx)
            else:
                # The portable CI pass treats signature-dependent pins as inputs.
                # Rust constructs every key and signature again from the fixed seeds.
                pair = pins["spends"][len(spends)]
            spends.append(pair)
            prev, witness = pair
            witnesses.append(witness)
            balance = state(account, prev, value, height)
        h = dict(version=3, parents=sorted(ids[k] for k in parents), timestamp_ns=START+time*TICK//2,
                 difficulty=bits, nonce=0, merkle_root=witness_root(witnesses), state_root=balance,
                 blue_score=len(accepted), height=height)
        pre = canonical_header(h, chain, False)
        for nonce in range(1024):
            proof = shake24(pre, nonce) if control else digest(matrix, pre, nonce)
            if int.from_bytes(proof, "big") <= target(bits):
                break
        else:
            raise ValueError("fixture nonce budget exhausted")
        h["nonce"] = nonce
        block = sha(canonical_header(h, chain, True))
        transcript.update(block + proof)
        ids.append(block.hex())
        headers.append(h)
        parent_sets.append(parents)
        paths.append(paths[selected] + [i])
        ancestors.append(past | {i})
        blues.append(accepted | {i})
        work.append(sum(credit(headers[j]["difficulty"], p) for j in blues[i] - {0}))
        if keys:
            blocks.append(dict(chain_id=chain, hash=ids[i], header=h, transactions=txs))
    if blues[32] != set(range(33)) - {7, 8} or headers[32]["blue_score"] != 30:
        raise ValueError("wrong blue past")
    # The optional accounting diagnostic consumes the exact non-genesis rows
    # used by the two pinned digests, in canonical order rather than file order.
    if orders is not None:
        orders[16], orders[32] = [], []
    prefix = order_digest(chain, ids, paths[16], parent_sets, ancestors, blues[16],
                          rows=None if orders is None else orders[16])
    order = order_digest(chain, ids, paths[32], parent_sets, ancestors, blues[32],
                         rows=None if orders is None else orders[32])
    if keys:
        data = json.dumps(blocks[:16], separators=(",", ":")).encode()
        snapshot = sha(data).hex()
        signature = signer_pin(keys[1], chain, root, ids[16], snapshot, prefix, headers[16])
    else:
        snapshot, signature = pins["snapshot"], pins["signature"]
    return dict(control=control, precision=p, address=account, config=config.hex(),
                chain=chain, genesis=root, spends=spends, bits=[h["difficulty"] for h in headers[1:]],
                checkpoint=ids[16], checkpoint_state=headers[16]["state_root"],
                checkpoint_order=prefix, final_order=order,
                snapshot=snapshot, signature=signature, tip=ids[32], state=balance,
                work=str(work[32]), transcript=transcript.hexdigest())


def check(conflict):
    fixture = FIXTURES / "pulsehash_v1_1_conflicts.json" if conflict else FIXTURE
    variants = [(a, p) for a in (False, True) for p in (0, 64)]
    if sys.argv[1:] in (["--emit"], ["--emit-conflicts"]):
        with tempfile.TemporaryDirectory() as folder:
            keys = (keypair(Path(folder), 17, 35), keypair(Path(folder), 49, 69))
            rows = [run(a, p, keys=keys, conflict=conflict) for a, p in variants]
            print(json.dumps(rows, indent=2))
        return
    if sys.argv[1:]:
        raise ValueError("use --emit or --emit-conflicts")
    pins = json.loads(fixture.read_text(encoding="utf-8"))
    rows = [run(a, p, pins=r, conflict=conflict) for (a, p), r in zip(variants, pins)]
    if len(rows) != 4 or rows != pins:
        raise ValueError("mixed study mismatch")
    for field in ("chain", "genesis", "checkpoint", "snapshot", "state", "tip", "transcript"):
        if len({r[field] for r in rows}) != 4:
            raise ValueError("identity not separated: " + field)
    for r in rows:
        print(f"PASS mixed conflict={conflict} control={r['control']} p={r['precision']} blue=30 red=2 tip={r['tip']}")


def check_d8(emit=False):
    if emit:
        with tempfile.TemporaryDirectory() as folder:
            keys = (keypair(Path(folder), 17, 35), keypair(Path(folder), 49, 69))
            rows = [run(False, 64, keys=keys, conflict=c, divisor=8) for c in (False, True)]
        print(json.dumps(rows, indent=2))
        return
    pins = json.loads(D8_FIXTURE.read_text(encoding="utf-8"))
    if len(pins) != 2:
        raise ValueError("expected mixed and conflict D=8 histories")
    for conflict, row in zip((False, True), pins):
        if run(False, 64, pins=row, conflict=conflict, divisor=8) != row:
            raise ValueError("D=8 history mismatch")
        print(f"PASS matrix Q64 D=8 conflict={conflict} tip={row['tip']}")


if __name__ == "__main__":
    if sys.argv[1:] == ["--emit-d8"]:
        check_d8(emit=True)
    elif sys.argv[1:]:
        check(sys.argv[1:] == ["--emit-conflicts"])
    else:
        check(False)
        check(True)
        check_d8()

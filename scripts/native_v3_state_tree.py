#!/usr/bin/env python3
"""Independent state root of native v3 blocks, from docs/STATE_ROOT_TREE_V3.md.

It builds the tree from the whole set of outputs, without the incremental changes of the
Rust code. Run it to check the pinned roots. Python standard library only.
"""
import hashlib

TAG = b"PulseDAG:state-tree:"

# Roots of 0, 1, 2 and 100 outputs made by `sample`. Rust pins the same values.
PINS = {
    0: "7122cde8d9c7f4290044f32fa2246037d840d279ec1939425d8455dd45c39761",
    1: "25b18e940d2d114b1cf4ff21b3e84eb0c2a1426824fbbe80bf2d8d66fc657edd",
    2: "af1440fc3b5175b7518551d2b60098c0569bda59868b0d954a5fa5313329f05f",
    100: "84b2fb8ffa5c76c33e853d88397636442326073485b7f99fd7da3ea769a7a50b",
}


def tagged(name, *fields):
    tag = TAG + name
    return hashlib.sha256(bytes([len(tag)]) + tag + b"".join(fields)).digest()


def u64(value):
    return value.to_bytes(8, "little")


def text(value):
    data = value.encode("utf-8")
    return u64(len(data)) + data


def top(leaves, bit=0):
    """Hash of the node over `leaves`, which agree on every bit before `bit`."""
    if len(leaves) == 1:
        return leaves[0][1]
    while True:
        sides = [], []
        for leaf in leaves:
            sides[leaf[0] >> (255 - bit) & 1].append(leaf)
        if all(sides):
            break
        bit += 1
    return tagged(b"node:v1", bit.to_bytes(2, "little"), *(top(side, bit + 1) for side in sides))


def state_root(rows):
    """`rows` maps (txid, index) to address, amount, coinbase and height."""
    leaves = []
    for (txid, index), coin in rows.items():
        outpoint = text(txid) + index.to_bytes(4, "little")
        key = tagged(b"key:v1", outpoint)
        leaf = tagged(b"leaf:v1", key, outpoint, text(coin["address"]), u64(coin["amount"]),
                      bytes([coin["coinbase"]]), u64(coin["height"]))
        leaves.append((int.from_bytes(key, "big"), leaf))
    return tagged(b"root:v1", u64(len(rows)), top(leaves) if leaves else b"").hex()


def sample(count):
    return {(hashlib.sha256(u64(n)).hexdigest(), n % 3): dict(
        address=f"pulseq{n % 97:058}", amount=n + 1, coinbase=n % 2 == 0, height=n)
        for n in range(count)}


if __name__ == "__main__":
    for count, pin in PINS.items():
        if state_root(sample(count)) != pin:
            raise ValueError(f"root of {count} outputs differs")
    print("PASS state tree roots of 0, 1, 2 and 100 outputs")

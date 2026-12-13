#!/usr/bin/env python3
"""Independent framing pins for the dormant pre-genesis identity study."""
import hashlib
import struct

DOMAIN = b"PulseDAG/PulseHash/pre-genesis-study/v1"

def lp(value):
    return struct.pack("<I", len(value)) + value

def commitment(network, algorithm, config, recipe):
    return hashlib.sha256(
        lp(DOMAIN) + lp(network) + bytes([algorithm]) * 32
        + bytes([config]) * 32 + lp(recipe)
    ).hexdigest()

def main():
    recipe = b"synthetic-genesis-recipe"
    rows = [
        (b"study-testnet", 17, 34, recipe, "b025a9b39a84657d6cc100493c96cd677955b52d11e8eb606a9740a8610228a0"),
        (b"study-mainnet", 17, 34, recipe, "dc9ea6a1f1481a4c0305759340de4e6843d5fdb45440d0671d46a2020a9b5c4e"),
        (b"study-testnet", 18, 34, recipe, "92a5c43ad932e59933fdaf42f03561d070077d57e36b68029f32cab10ba4043c"),
        (b"study-testnet", 17, 35, recipe, "bba206d903f035f919dbb86de317d734e43be4f13d958c2228c5ebd2d448d2a9"),
        (b"study-testnet", 17, 34, recipe + b"!", "8bf540a044923c753d09dbab8e8f64fd5e8cf6dfe5d7d80acc527766ad9d38d0"),
    ]
    for network, algorithm, config, data, expected in rows:
        if commitment(network, algorithm, config, data) != expected:
            raise ValueError("identity framing mismatch")
    print("PASS 5 synthetic pre-genesis commitment pins")

if __name__ == "__main__":
    main()

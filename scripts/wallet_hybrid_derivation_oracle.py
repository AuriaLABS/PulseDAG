#!/usr/bin/env python3
"""Independent oracle for wallet hybrid key derivation (PQ-05, internal audit #1601).

Re-derives, without any PulseDAG Rust code, every value pinned by
`golden_hybrid_derivation_vectors` and `golden_hybrid_addresses_and_paths` in
`crates/pulsedag-wallet/src/hybrid.rs`:

- BIP-39 seed: PBKDF2-HMAC-SHA512, 2048 rounds (BIP-39);
- network components: SHA-256 network-domain digest, four 31-bit words;
- SLIP-0010 Ed25519 hardened chain and the independent ML-DSA-65 seed chain;
- Ed25519 public key: RFC 8032 section 5.1.5, implemented here;
- ML-DSA-65 public key: FIPS 204 ML-DSA.KeyGen_internal(xi) from the pinned
  third-party `dilithium-py` package, not the `fips204` crate used by Rust;
- `pulseq1` address: SHA3-256 commitment and BIP-350 bech32m, implemented here.

The vectors are read from the Rust source, so the oracle checks exactly what
the Rust test pins. Python standard library plus `dilithium-py` only.
Dormant test evidence, NOT consensus and NOT external review.
"""
import argparse
import hashlib
import hmac
import json
import re
import unicodedata
from pathlib import Path

HYBRID_RS = Path(__file__).resolve().parents[1] / "crates/pulsedag-wallet/src/hybrid.rs"
MNEMONIC = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about"
NETWORK_PROFILE = "public-testnet-v2.4.0-candidate"
CHAIN_ID = "pulsedag-public-testnet-v2.4.0-candidate"
DERIVATION_DOMAIN = 0x5055_4C53  # ASCII "PULS"
HYBRID_VERSION = 2
HARDENED = 0x8000_0000
NETWORK_DOMAIN = b"PulseDAG:wallet-network:v1"
ED25519_LABEL = b"ed25519 seed"
ML_DSA_LABEL = b"PulseDAG ml-dsa-65 seed v1"
PQ_ADDRESS_DOMAIN = b"PulseDAG:pq-address:v1"
PQ_ADDRESS_HRP = "pulseq"


def require(condition, reason):
    if not condition:
        raise SystemExit(f"FAIL: {reason}")


# --- BIP-39 and SLIP-0010 -------------------------------------------------

def bip39_seed(mnemonic, passphrase=""):
    words = unicodedata.normalize("NFKD", mnemonic).encode()
    salt = ("mnemonic" + unicodedata.normalize("NFKD", passphrase)).encode()
    return hashlib.pbkdf2_hmac("sha512", words, salt, 2048)


def network_components(profile, chain_id):
    h = hashlib.sha256(NETWORK_DOMAIN)
    for part in (profile.encode(), chain_id.encode()):
        h.update(len(part).to_bytes(4, "big") + part)
    digest = h.digest()
    return [int.from_bytes(digest[i:i + 4], "big") & 0x7FFF_FFFF for i in range(0, 16, 4)]


def hardened_chain(label, seed, components):
    master = hmac.new(label, seed, hashlib.sha512).digest()
    key, chain = master[:32], master[32:]
    for component in components:
        require(component < HARDENED, "component must fit 31 bits before hardening")
        data = b"\x00" + key + (component | HARDENED).to_bytes(4, "big")
        child = hmac.new(chain, data, hashlib.sha512).digest()
        key, chain = child[:32], child[32:]
    return key


# --- Ed25519 public key (RFC 8032) ----------------------------------------

P = 2**255 - 19
L_ORDER = 2**252 + 27742317777372353535851937790883648493
D = -121665 * pow(121666, P - 2, P) % P
BY = 4 * pow(5, P - 2, P) % P
BX = 15112221349535400772501151409588531511454012693041857206046113283949847762202
BASE = (BX, BY, 1, BX * BY % P)


def point_add(p, q):
    a = (p[1] - p[0]) * (q[1] - q[0]) % P
    b = (p[1] + p[0]) * (q[1] + q[0]) % P
    c = 2 * p[3] * q[3] * D % P
    d = 2 * p[2] * q[2] % P
    e, f, g, h = b - a, d - c, d + c, b + a
    return (e * f % P, g * h % P, f * g % P, e * h % P)


def scalar_mult(s, point):
    result = (0, 1, 1, 0)
    while s:
        if s & 1:
            result = point_add(result, point)
        point = point_add(point, point)
        s >>= 1
    return result


def ed25519_public_key(secret):
    h = hashlib.sha512(secret).digest()
    a = int.from_bytes(h[:32], "little")
    a &= (1 << 254) - 8
    a |= 1 << 254
    x, y, z, _ = scalar_mult(a, BASE)
    zi = pow(z, P - 2, P)
    x, y = x * zi % P, y * zi % P
    return (y | ((x & 1) << 255)).to_bytes(32, "little")


# --- pulseq1 address (SHA3-256 + bech32m) ---------------------------------

BECH32_CHARSET = "qpzry9x8gf2tvdw0s3jn54khce6mua7l"


def bech32_polymod(values):
    generator = [0x3B6A57B2, 0x26508E6D, 0x1EA119FA, 0x3D4233DD, 0x2A1462B3]
    chk = 1
    for value in values:
        top = chk >> 25
        chk = (chk & 0x1FFFFFF) << 5 ^ value
        for i in range(5):
            chk ^= generator[i] if (top >> i) & 1 else 0
    return chk


def to_5bit(data8):
    acc, bits, data5 = 0, 0, []
    for byte in data8:
        acc = (acc << 8) | byte
        bits += 8
        while bits >= 5:
            bits -= 5
            data5.append((acc >> bits) & 31)
    if bits:
        data5.append((acc << (5 - bits)) & 31)
    return data5


def bech32m_encode(hrp, data5):
    expanded = [ord(c) >> 5 for c in hrp] + [0] + [ord(c) & 31 for c in hrp]
    polymod = bech32_polymod(expanded + data5 + [0] * 6) ^ 0x2BC830A3
    checksum = [(polymod >> 5 * (5 - i)) & 31 for i in range(6)]
    return hrp + "1" + "".join(BECH32_CHARSET[d] for d in data5 + checksum)


def pq_address(ed_public, ml_public):
    h = hashlib.sha3_256(PQ_ADDRESS_DOMAIN)
    for part in (ed_public, ml_public):
        h.update(len(part).to_bytes(4, "little") + part)
    # Witness-style version symbol 0, then the 32-byte commitment in 5-bit groups.
    return bech32m_encode(PQ_ADDRESS_HRP, [0] + to_5bit(h.digest()))


# --- Oracle ----------------------------------------------------------------

def derive(seed, index, ml_dsa_65):
    components = [DERIVATION_DOMAIN, HYBRID_VERSION,
                  *network_components(NETWORK_PROFILE, CHAIN_ID), 0, 0, index]
    ed_public = ed25519_public_key(hardened_chain(ED25519_LABEL, seed, components))
    xi = hardened_chain(ML_DSA_LABEL, seed, components)
    ml_public, _ = ml_dsa_65.key_derive(xi)
    return {
        "index": index,
        "path": "m/" + "/".join(f"{c}'" for c in components),
        "ed25519_public": ed_public.hex(),
        "xi": xi.hex(),
        "ml_dsa_65_public_sha256": hashlib.sha256(ml_public).hexdigest(),
        "address": pq_address(ed_public, ml_public),
    }


def pinned_vectors():
    text = HYBRID_RS.read_text(encoding="utf-8")
    block = text[text.index("const GOLDEN"):]
    rows = re.findall(r'\(\s*(\d+),\s*"([0-9a-f]{64})",\s*"([0-9a-f]{64})",\s*"([0-9a-f]{64})",\s*\)', block)
    require(len(rows) == 3, f"expected 3 pinned vectors, found {len(rows)}")
    block = text[text.index("const GOLDEN_ADDRESSES"):]
    addresses = re.findall(r'\(\s*(\d+),\s*"(m/[^"]+)",\s*"(pulseq1[a-z0-9]+)",\s*\)', block)
    require(len(addresses) == 3, f"expected 3 pinned addresses, found {len(addresses)}")
    by_index = {int(i): (path, address) for i, path, address in addresses}
    return [(int(i), ed, xi, ml, *by_index[int(i)]) for i, ed, xi, ml in rows]


def self_test():
    # RFC 8032 section 7.1, test 1.
    secret = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
    require(ed25519_public_key(secret).hex() ==
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a", "RFC 8032 vector")
    # BIP-39 reference vector (TREZOR passphrase), first entry.
    require(bip39_seed(MNEMONIC, "TREZOR").hex().startswith("c55257c360c07c72029aebc1b53c05ed"),
            "BIP-39 vector")
    # SLIP-0010 Ed25519 test vector 1, chain m/0'.
    tv = bytes.fromhex("000102030405060708090a0b0c0d0e0f")
    require(hardened_chain(ED25519_LABEL, tv, [0]).hex() ==
            "68e0fe46dfb67e368c75379acec591dad19df3cde26e63b93a8e704f1dade7a3", "SLIP-0010 vector")
    # BIP-350 bech32m: a valid checksum leaves the constant.
    require(bech32m_encode("a", []) == "a1lqfn3a", "bech32m vector")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--json", action="store_true", help="print derived vectors as JSON")
    args = parser.parse_args()
    from dilithium_py.ml_dsa import ML_DSA_65  # pinned third-party implementation

    self_test()
    seed = bip39_seed(MNEMONIC)
    derived = []
    for index, ed_public, xi, ml_sha256, path, address in pinned_vectors():
        vector = derive(seed, index, ML_DSA_65)
        require(vector["path"] == path, f"derivation path, index {index}")
        require(vector["address"] == address, f"pulseq1 address, index {index}")
        require(vector["ed25519_public"] == ed_public, f"Ed25519 public key, index {index}")
        require(vector["xi"] == xi, f"ML-DSA-65 seed xi, index {index}")
        require(vector["ml_dsa_65_public_sha256"] == ml_sha256, f"ML-DSA-65 public key, index {index}")
        derived.append(vector)
    if args.json:
        print(json.dumps(derived, indent=2))
    print(f"PASS: {len(derived)} pinned hybrid wallet vectors reproduced independently "
          "(BIP-39, SLIP-0010, RFC 8032, ML-DSA-65 via dilithium-py)")


if __name__ == "__main__":
    main()

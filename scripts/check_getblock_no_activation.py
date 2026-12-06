#!/usr/bin/env python3
"""Source/config guard for the dormant direct GetBlock pilot.

This is a supplementary source-level regression, not proof of runtime
unreachability. Both layouts are supported during the ENG-01 extraction.
"""
import argparse
import re
import sys
import tempfile
from pathlib import Path

LIB = Path("crates/pulsedag-p2p/src/lib.rs")
MODULE = LIB.with_name("getblock.rs")
CONFIG = Path("configs/public-testnet/node.env.template")
OFF = r"(?m)^[ \t]*(?:pub\(super\) )?const DIRECT_GETBLOCK_LIVE_REQUESTS_ENABLED: bool = false;[ \t]*$"
OUTBOUND = r"(?m)^[ \t]*ProtocolSupport::Outbound,[ \t]*$"


def check(root):
    lib = (root / LIB).read_text(encoding="utf-8")
    split = bool(re.search(r"(?m)^mod getblock;[ \t]*$", lib))
    if split != (root / MODULE).is_file():
        raise ValueError("GetBlock module declaration/file mismatch")
    sources = [lib]
    owner = lib
    if split:
        owner = (root / MODULE).read_text(encoding="utf-8")
        sources.append(owner)
    if len(re.findall(OFF, owner)) != 1 or sum(len(re.findall(OFF, s)) for s in sources) != 1:
        raise ValueError("expected exactly one hard-OFF declaration in its owner")
    if not re.search(OUTBOUND, owner):
        raise ValueError("missing outbound-only protocol entry")
    for s in sources:
        if "ProtocolSupport::Full" in s:
            raise ValueError("production inbound GetBlock not approved")
        if ".direct_getblock.send_request(" in s:
            raise ValueError("production direct GetBlock send not approved")
    config = (root / CONFIG).read_text(encoding="utf-8").splitlines()
    for key in ("PULSEDAG_P2P_ENABLED", "PULSEDAG_CONTRACTS_ENABLED"):
        assignments = [line for line in config if re.match(r"^\s*(?:export\s+)?" + key + r"\s*=", line)]
        if assignments != [key + "=false"]:
            raise ValueError("expected one explicit false assignment: " + key)


def self_test():
    off = "const DIRECT_GETBLOCK_LIVE_REQUESTS_ENABLED: bool = false;\n"
    outbound = "    ProtocolSupport::Outbound,\n"
    config = "PULSEDAG_P2P_ENABLED=false\nPULSEDAG_CONTRACTS_ENABLED=false\n"
    positive = [
        ("monolithic", off + outbound, None, config),
        ("modular", "mod getblock;\n", "pub(super) " + off + outbound, config),
    ]
    negative = [
        ("missing module", "mod getblock;\n", None, config),
        ("orphan module", off + outbound, off + outbound, config),
        ("enabled flag", off.replace("false", "true") + outbound, None, config),
        ("commented flag", "// " + off + outbound, None, config),
        ("duplicate flag", off + off + outbound, None, config),
        ("commented outbound", off + "// " + outbound, None, config),
        ("full in lib", off + outbound + "ProtocolSupport::Full\n", None, config),
        ("full in module", "mod getblock;\n", off + outbound + "ProtocolSupport::Full\n", config),
        ("send in lib", off + outbound + ".direct_getblock.send_request(\n", None, config),
        ("send in module", "mod getblock;\n", off + outbound + ".direct_getblock.send_request(\n", config),
        ("P2P enabled", off + outbound, None, config.replace("P2P_ENABLED=false", "P2P_ENABLED=true")),
        ("contracts enabled", off + outbound, None, config.replace("CONTRACTS_ENABLED=false", "CONTRACTS_ENABLED=true")),
        ("duplicate config", off + outbound, None, config + "PULSEDAG_P2P_ENABLED=true\n"),
    ]
    for expected, cases in ((True, positive), (False, negative)):
        for name, lib, module, cfg in cases:
            with tempfile.TemporaryDirectory() as temp:
                root = Path(temp)
                (root / LIB).parent.mkdir(parents=True)
                (root / CONFIG).parent.mkdir(parents=True)
                (root / LIB).write_text(lib, encoding="utf-8")
                if module is not None:
                    (root / MODULE).write_text(module, encoding="utf-8")
                (root / CONFIG).write_text(cfg, encoding="utf-8")
                try:
                    check(root)
                    passed = True
                except ValueError:
                    passed = False
                if passed != expected:
                    raise ValueError("self-test failed: " + name)
                print("PASS:", name)
    print(f"PASS: {len(positive)} positive and {len(negative)} negative guard fixtures")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    try:
        if args.self_test:
            self_test()
        else:
            check(Path(__file__).resolve().parents[1])
            print("PASS: dormant GetBlock source and config guards")
    except (OSError, ValueError) as err:
        print(f"GetBlock guard: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())

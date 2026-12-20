#!/usr/bin/env python3
"""Check native candidate isolation without treating grep errors as absence."""
import argparse
import re
import sys
import tempfile
from pathlib import Path

from check_getblock_no_activation import CONFIG, LIB, MODULE, check as check_live_gates

DAEMON = Path("apps/pulsedagd/src/main.rs")
CANDIDATE = "native_v3_getblock_candidate_v1::"
P2P_MARKERS = (
    CANDIDATE,
    "native_v3_getblock_correlation_v1::",
    "native_v3_sync_recovery_v1::",
    "native_v3_noise_pull_controller_v1::",
)
DAEMON_MARKERS = (
    "native_v3_accepted_getblock_authority::",
    "NativeV3AcceptedRocksDbReadOnlyV1::open",
)
SCOPES = ("p2p", "accepted-reader", "noise-32")


def reject_markers(path, text, markers):
    for marker in markers:
        if marker in text:
            raise ValueError(f"{path}: forbidden native GetBlock use: {marker}")


def check(root, scope):
    check_live_gates(root)
    if scope == "accepted-reader":
        text = (root / DAEMON).read_text(encoding="utf-8")
        if not re.search(r"(?m)^[ \t]*mod native_v3_accepted_getblock_authority;[ \t]*$", text):
            raise ValueError("missing accepted-reader module declaration")
        reject_markers(DAEMON, text, DAEMON_MARKERS)
    else:
        markers = P2P_MARKERS if scope == "p2p" else (CANDIDATE,)
        for path in (LIB, MODULE):
            # A missing or unreadable file is an error, never a successful absence check.
            reject_markers(path, (root / path).read_text(encoding="utf-8"), markers)


def self_test():
    from check_getblock_no_activation import self_test as test_live_gates

    test_live_gates()
    base = {
        LIB: "mod getblock;\n",
        MODULE: "const DIRECT_GETBLOCK_LIVE_REQUESTS_ENABLED: bool = false;\n    ProtocolSupport::Outbound,\n",
        CONFIG: "PULSEDAG_P2P_ENABLED=false\nPULSEDAG_CONTRACTS_ENABLED=false\n",
        DAEMON: "mod native_v3_accepted_getblock_authority;\n",
    }
    count = 0
    for scope in SCOPES:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            for path, content in base.items():
                target = root / path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(content, encoding="utf-8")
            check(root, scope)
            targets = (
                ((DAEMON, DAEMON_MARKERS),)
                if scope == "accepted-reader"
                else tuple((path, P2P_MARKERS if scope == "p2p" else (CANDIDATE,)) for path in (LIB, MODULE))
            )
            faults = [(path, base[path] + marker + "\n") for path, markers in targets for marker in markers]
            faults += [(path, value) for path in (LIB, MODULE, CONFIG) for value in (None, b"\xff")]
            if scope == "accepted-reader":
                faults += [(DAEMON, value) for value in (None, b"\xff", "// " + base[DAEMON])]
            for path, contents in faults:
                target = root / path
                try:
                    if contents is None:
                        target.unlink()
                    elif isinstance(contents, bytes):
                        target.write_bytes(contents)
                    else:
                        target.write_text(contents, encoding="utf-8")
                    try:
                        check(root, scope)
                    except (OSError, ValueError):
                        count += 1
                    else:
                        raise AssertionError(f"guard accepted {scope}, {path}, {contents!r}")
                finally:
                    target.write_text(base[path], encoding="utf-8")
            check(root, scope)
    print(f"PASS: {len(SCOPES)} native guard scopes and {count} rejected fixtures")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group(required=True)
    modes.add_argument("--scope", choices=SCOPES)
    modes.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    try:
        if args.self_test:
            self_test()
        else:
            check(Path(__file__).resolve().parents[1], args.scope)
            print(f"PASS: inactive native GetBlock {args.scope} guards")
    except (OSError, ValueError) as err:
        print(f"Native GetBlock guard: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())

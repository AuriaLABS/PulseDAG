#!/usr/bin/env python3
"""PQ-12 review snapshot generator and dossier consistency check (#1601).

Standard library only. Everything is read from one git revision (default HEAD),
never from the working tree, so the output describes exactly what a reviewer
would check out.

    python3 -I scripts/pq12_review_snapshot.py                 # print section 0 for HEAD
    python3 -I scripts/pq12_review_snapshot.py --check         # dossier consistency
    python3 -I scripts/pq12_review_snapshot.py --rev snapshot --check --require-snapshot
    python3 -I scripts/pq12_review_snapshot.py --rev <sha> --check --require-snapshot

The dossier is read from --dossier-rev (default HEAD); code is read from --rev
(default HEAD; the word `snapshot` means the commit named in the dossier's
section 0).

--check verifies, at --rev, that the dossier's vector SHA-256 values match the
vector files, and that every file, test, script, fuzz target and workflow the
dossier cites exists. --require-snapshot also requires section 0 (commit, tree,
Cargo.lock SHA-256) to describe --rev exactly: with `--rev snapshot` this proves the
recorded snapshot is self-consistent; with the hand-off commit it proves the table
was refreshed.
"""

from __future__ import annotations

import argparse
import hashlib
import re
import subprocess
import sys

DOSSIER = "docs/PQ12_EXTERNAL_REVIEW_DOSSIER.md"
VECTOR_DIR = "crates/pulsedag-crypto/tests/vectors/"


def git(*args: str) -> bytes:
    return subprocess.run(
        ["git", *args], check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE
    ).stdout


def exists(rev: str, path: str) -> bool:
    return (
        subprocess.run(
            ["git", "cat-file", "-e", f"{rev}:{path}"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        ).returncode
        == 0
    )


def show(rev: str, path: str) -> bytes:
    return git("show", f"{rev}:{path}")


def section(text: str, start: str, end: str) -> str:
    begin = text.index(start)
    stop = text.index(end, begin + len(start))
    return text[begin:stop]


def snapshot(rev: str) -> dict[str, str]:
    commit = git("rev-parse", f"{rev}^{{commit}}").decode().strip()
    tree = git("rev-parse", f"{rev}^{{tree}}").decode().strip()
    lock = hashlib.sha256(show(rev, "Cargo.lock")).hexdigest()
    toolchain = show(rev, "rust-toolchain.toml").decode()
    channel = re.search(r'^channel\s*=\s*"([^"]+)"', toolchain, re.M)
    profile = re.search(r'^profile\s*=\s*"([^"]+)"', toolchain, re.M)
    return {
        "commit": commit,
        "tree": tree,
        "lock": lock,
        "channel": channel.group(1) if channel else "?",
        "profile": profile.group(1) if profile else "?",
    }


def snapshot_table(snap: dict[str, str]) -> str:
    return "\n".join(
        [
            "| Item | Value |",
            "|---|---|",
            f"| Commit (`main`) | `{snap['commit']}` |",
            f"| Tree | `{snap['tree']}` |",
            f"| `Cargo.lock` SHA-256 | `{snap['lock']}` |",
            f"| Toolchain | `rust-toolchain.toml`: Rust `{snap['channel']}`, profile `{snap['profile']}` |",
            "| CI targets | `x86_64-unknown-linux-gnu` (ubuntu-24.04), `x86_64-pc-windows-msvc` (windows-latest) |",
        ]
    )


def check_vectors(rev: str, dossier: str, errors: list[str]) -> int:
    rows = re.findall(r"^\| `([A-Za-z0-9_.-]+\.json)` \| `([0-9a-f]{64})` \|$", dossier, re.M)
    if not rows:
        errors.append("no vector SHA-256 rows found in the dossier")
    for name, expected in rows:
        path = VECTOR_DIR + name
        if not exists(rev, path):
            errors.append(f"vector file missing: {path}")
            continue
        actual = hashlib.sha256(show(rev, path)).hexdigest()
        if actual != expected:
            errors.append(f"vector SHA-256 drift: {name}: dossier {expected}, file {actual}")
    return len(rows)


def check_scope(rev: str, dossier: str, errors: list[str]) -> int:
    scope = section(dossier, "## 1. Scope", "**Layers")
    count = 0
    for line in scope.splitlines():
        if not line.startswith("| ") or line.startswith("| Area") or line.startswith("|---"):
            continue
        cells = line.strip("|").split("|")
        if len(cells) < 2:
            continue
        base = ""
        for token in re.findall(r"`([^`]+\.rs)`", cells[1]):
            path = token if "/" in token else base + token
            if "/" in token:
                base = token.rsplit("/", 1)[0] + "/"
            count += 1
            if not exists(rev, path):
                errors.append(f"scope file missing: {path}")
    return count


def check_evidence(rev: str, dossier: str, errors: list[str]) -> int:
    evidence = section(dossier, "## 6. Evidence", "Vector files")
    count = 0
    for line in evidence.splitlines():
        if not line.startswith("| ") or line.startswith("| Evidence") or line.startswith("|---"):
            continue
        for command in re.findall(r"`([^`]+)`", line):
            crate = re.search(r"-p (\S+)", command)
            crate_dir = f"crates/{crate.group(1)}/" if crate else ""
            exact = re.search(r"--exact (\S+)", command)
            test = re.search(r"--test (\S+)", command)
            lib = re.search(r"--lib (\w+)(?:::tests)?\b", command)
            script = re.search(r"(scripts/\S+\.py)", command)
            if exact and crate_dir:
                *modules, name = exact.group(1).split("::")
                modules = [m for m in modules if m != "tests"]
                path = crate_dir + "src/" + "/".join(modules) + ".rs"
                count += 1
                if not exists(rev, path):
                    errors.append(f"evidence module missing: {path}")
                elif not re.search(rf"\bfn {re.escape(name)}\s*\(", show(rev, path).decode()):
                    errors.append(f"evidence test missing: {exact.group(1)} in {path}")
            elif test and crate_dir:
                path = f"{crate_dir}tests/{test.group(1)}.rs"
                count += 1
                if not exists(rev, path):
                    errors.append(f"evidence test target missing: {path}")
            elif lib and crate_dir:
                path = f"{crate_dir}src/{lib.group(1)}.rs"
                count += 1
                if not exists(rev, path):
                    errors.append(f"evidence module missing: {path}")
            elif script:
                count += 1
                if not exists(rev, script.group(1)):
                    errors.append(f"evidence script missing: {script.group(1)}")
            elif command.startswith("fuzz/"):
                count += 1
                if not exists(rev, command):
                    errors.append(f"fuzz target missing: {command}")
            elif re.fullmatch(r"[a-z0-9-]+", command) and "workflow" in line:
                count += 1
                if not exists(rev, f".github/workflows/{command}.yml"):
                    errors.append(f"workflow missing: .github/workflows/{command}.yml")
    return count


def check_snapshot(dossier: str, snap: dict[str, str], errors: list[str]) -> None:
    table = section(dossier, "## 0. Review snapshot", "## 1. Scope")
    for label, key in (("Commit", "commit"), ("Tree", "tree"), ("SHA-256", "lock")):
        match = re.search(rf"^\|[^|]*{label}[^|]*\| `([0-9a-f]{{40,64}})` \|$", table, re.M)
        if not match:
            errors.append(f"section 0: no {label} row")
        elif match.group(1) != snap[key]:
            errors.append(f"section 0: {label} is {match.group(1)}, revision has {snap[key]}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--rev", default="HEAD")
    parser.add_argument("--dossier-rev", default="HEAD")
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--require-snapshot", action="store_true")
    args = parser.parse_args()

    dossier = show(args.dossier_rev, DOSSIER).decode()
    if args.rev == "snapshot":
        recorded = re.search(
            r"^\| Commit \(`main`\) \| `([0-9a-f]{40})` \|$",
            section(dossier, "## 0. Review snapshot", "## 1. Scope"),
            re.M,
        )
        if not recorded:
            print("ERROR: section 0 names no commit")
            return 1
        args.rev = recorded.group(1)
    snap = snapshot(args.rev)
    print(f"PQ-12 review snapshot for {args.rev}:\n")
    print(snapshot_table(snap))
    if not (args.check or args.require_snapshot):
        return 0

    errors: list[str] = []
    vectors = check_vectors(args.rev, dossier, errors)
    scope = check_scope(args.rev, dossier, errors)
    evidence = check_evidence(args.rev, dossier, errors)
    if args.require_snapshot:
        check_snapshot(dossier, snap, errors)
    print(
        f"\nchecked {vectors} vector hashes, {scope} scope files, {evidence} evidence references"
        + (", section 0" if args.require_snapshot else "")
    )
    for error in errors:
        print(f"ERROR: {error}")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())

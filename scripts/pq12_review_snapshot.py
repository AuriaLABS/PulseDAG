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
import json
import re
import subprocess
import sys

DOSSIER = "docs/PQ12_EXTERNAL_REVIEW_DOSSIER.md"
MANIFEST = "scripts/pq12_dossier_manifest.json"
MANIFEST_VERSION = 1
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


def check_vectors(rev: str, dossier: str, errors: list[str]) -> list[str]:
    # Every row whose first cell names a .json file is a vector row; its hash cell
    # is validated, so a malformed hash is reported instead of skipped.
    table = section(dossier, "Vector files", "CI runs")
    rows = re.findall(r"^\| `([^`]+\.json)` \|([^|]*)\|$", table, re.M)
    if not rows:
        errors.append("no vector SHA-256 rows found in the dossier")
    for name, cell in rows:
        hashed = re.fullmatch(r"\s*`([0-9a-f]{64})`\s*", cell)
        if not hashed:
            errors.append(f"vector hash malformed for {name}: {cell.strip()!r}")
            continue
        path = VECTOR_DIR + name
        if not exists(rev, path):
            errors.append(f"vector file missing: {path}")
            continue
        actual = hashlib.sha256(show(rev, path)).hexdigest()
        if actual != hashed.group(1):
            errors.append(f"vector SHA-256 drift: {name}: dossier {hashed.group(1)}, file {actual}")
    return [name for name, _ in rows]


def check_scope(rev: str, dossier: str, errors: list[str]) -> list[str]:
    scope = section(dossier, "## 1. Scope", "**Layers")
    seen: list[str] = []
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
            seen.append(f"{cells[0].strip()}: {path}")
            if not exists(rev, path):
                errors.append(f"scope file missing: {path}")
    return seen


def conditional(attributes: str) -> bool:
    """True if code attributes could stop an item from being built or run by
    default: any `cfg` other than exactly `cfg(test)`, any `cfg_attr`, `ignore`."""
    for cfg in re.findall(r"#\s*\[\s*(cfg_attr|cfg|ignore)\b([^\]]*)\]", attributes):
        kind, rest = cfg
        if kind != "cfg" or re.sub(r"\s", "", rest) != "(test)":
            return True
    return False


def rust_items(
    text: str,
) -> tuple[list[tuple[str, tuple[str, ...], str]], list[tuple[str, tuple[str, ...], str]]]:
    """Lists every `fn` with its enclosing inline-module chain and whether it is a
    `#[test]`. A small lexer skips comments, strings, raw strings and char literals,
    so their braces, `mod` words and `#[test]` text do not count; only code since
    the last `{`, `}` or `;` decides whether a `{` opens a module and whether a
    `fn` carries `#[test]`. Any other `{` opens an anonymous block."""
    found: list[tuple[str, tuple[str, ...], str]] = []
    # Out-of-line `mod name;` declarations: (name, enclosing chain, code attributes).
    declared: list[tuple[str, tuple[str, ...], str]] = []
    stack: list[tuple[str | None, bool]] = []  # (module name, conditional)
    file_conditional = False
    inner_prefix: str | None = None
    inner_depth = 0
    i, n = 0, len(text)
    code: list[str] = []  # code characters since the last boundary
    while i < n:
        c = text[i]
        if text.startswith("//", i):
            j = text.find("\n", i)
            i = n if j < 0 else j
            code.append(" ")
            continue
        if text.startswith("/*", i):
            depth, i = 1, i + 2
            while i < n and depth:
                if text.startswith("/*", i):
                    depth, i = depth + 1, i + 2
                elif text.startswith("*/", i):
                    depth, i = depth - 1, i + 2
                else:
                    i += 1
            code.append(" ")
            continue
        raw = re.compile(r'b?r(#*)"').match(text, i)
        if raw and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_")):
            close = '"' + raw.group(1)
            j = text.find(close, raw.end())
            i = n if j < 0 else j + len(close)
            code.append(" ")
            continue
        if c == '"':
            i += 1
            while i < n and text[i] != '"':
                i += 2 if text[i] == "\\" else 1
            i += 1
            code.append(" ")
            continue
        if c == "'":
            char = re.compile(r"'(?:\\(?:[nrt0'\"\\]|x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]+\})|[^\\'])'").match(text, i)
            if char:
                i = char.end()
                code.append(" ")
            else:
                code.append(c)
                i += 1
            continue
        # Inner attributes apply to the enclosing file or module, not merely
        # to the next item. Collect bracket-balanced attribute tokens after
        # skipping comments/literals; braces inside attributes are not scopes.
        if inner_prefix is not None:
            code.append(c)
            if c == "[":
                inner_depth += 1
            elif c == "]":
                inner_depth -= 1
                if inner_depth == 0:
                    attribute = re.sub(r"^#\s*!\s*", "#", "".join(code))
                    if conditional(attribute):
                        if stack:
                            name, _ = stack[-1]
                            stack[-1] = (name, True)
                        else:
                            file_conditional = True
                    code = [inner_prefix]
                    inner_prefix = None
            i += 1
            continue
        if c == "[":
            head = "".join(code)
            inner = re.search(r"#\s*!\s*$", head)
            if inner:
                inner_prefix = head[:inner.start()]
                code = [inner.group(0), "["]
                inner_depth = 1
                i += 1
                continue
        if c == "{":
            head = "".join(code)
            module = re.search(r"\bmod\s+([A-Za-z_][A-Za-z0-9_]*)\s*$", head)
            stack.append((module.group(1), conditional(head)) if module else (None, False))
            i += 1
            code = []
            continue
        if c == "}":
            if stack:
                stack.pop()
            i += 1
            code = []
            continue
        if c == ";":
            head = "".join(code)
            module = re.search(r"\bmod\s+([A-Za-z_][A-Za-z0-9_]*)\s*$", head)
            if module:
                chain = tuple(m for m, _ in stack if m is not None)
                if file_conditional or any(gated for _, gated in stack):
                    head = "#[cfg(any())] " + head
                declared.append((module.group(1), chain, head))
            i += 1
            code = []
            continue
        fn = re.compile(r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)").match(text, i)
        if fn and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_")):
            chain = tuple(m for m, _ in stack if m is not None)
            if any(m is None for m, _ in stack):
                chain = ("<block>",) + chain  # fn nested in a non-module block
            head = "".join(code)
            if re.search(r"#\s*\[\s*test\s*\]", head) is None:
                status = "plain"
            elif file_conditional or conditional(head) or any(c for _, c in stack):
                status = "conditional"  # cfg-gated, cfg_attr or #[ignore]
            else:
                status = "test"
            found.append((fn.group(1), chain, status))
            code.append(fn.group(0))
            i = fn.end()
            continue
        code.append(c)
        i += 1
    return found, declared


def rust_functions(text: str) -> list[tuple[str, tuple[str, ...], str]]:
    return rust_items(text)[0]


def resolve_rust(rev: str, crate_dir: str, path: str, final_fn: bool) -> str | None:
    """Checks a Rust test path from the crate root; returns an error or None.

    The first segment is a source file (`src/<seg>.rs` or `src/<seg>/mod.rs`). With
    final_fn (an `--exact` citation) a `#[test] fn` with the last segment's name
    must sit in exactly the inline-module chain given by the middle segments;
    otherwise (a `--lib` filter) at least one `#[test] fn` must sit inside the
    module chain given by the remaining segments. Fails closed.
    """
    segments = path.split("::")
    if not all(re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", seg) for seg in segments):
        return f"unsupported test path {path!r}"
    if final_fn and len(segments) < 2:
        return f"exact test path {path!r} names no module"
    # The first segment must be declared plainly at the library root: `mod <seg>;`
    # in src/lib.rs, with no `#[path]` and no condition, so that the file below is
    # really the module the citation names.
    root = f"{crate_dir}src/lib.rs"
    if not exists(rev, root):
        return f"library root missing for {path!r}: {root}"
    declarations = [
        attrs for name, chain, attrs in rust_items(show(rev, root).decode())[1]
        if name == segments[0] and chain == ()
    ]
    if len(declarations) != 1:
        return f"module `{segments[0]}` of {path!r} is not declared once in {root}"
    if re.search(r"#\s*\[\s*path\b", declarations[0]) or conditional(declarations[0]):
        return f"module `{segments[0]}` of {path!r} is declared with #[path] or a condition in {root}"
    candidates = [f"{crate_dir}src/{segments[0]}.rs", f"{crate_dir}src/{segments[0]}/mod.rs"]
    source = next((c for c in candidates if exists(rev, c)), None)
    if source is None:
        return f"module file missing for {path!r}: {candidates[0]}"
    functions = rust_functions(show(rev, source).decode())
    if final_fn:
        chain, name = tuple(segments[1:-1]), segments[-1]
        statuses = {t for f, c, t in functions if f == name and c == chain}
        if "test" not in statuses:
            if "conditional" in statuses:
                return f"test `{path}` is conditionally compiled or ignored in {source}"
            return f"test `{path}` not found in {source}"
    else:
        chain = tuple(segments[1:])
        statuses = {t for _, c, t in functions if c[: len(chain)] == chain}
        if "test" not in statuses:
            if "conditional" in statuses:
                return f"tests under `{path}` are all conditionally compiled or ignored in {source}"
            return f"no #[test] under `{path}` in {source}"
    return None


def check_evidence(rev: str, dossier: str, errors: list[str]) -> list[str]:
    # Every backticked citation in the evidence table must be one of the forms
    # below and must resolve; anything else is rejected rather than ignored.
    evidence = section(dossier, "## 6. Evidence", "Vector files")
    seen: list[str] = []
    for line in evidence.splitlines():
        if not line.startswith("| ") or line.startswith("| Evidence") or line.startswith("|---"):
            continue
        for command in re.findall(r"`([^`]+)`", line):
            seen.append(command)
            crate = re.search(r"(?:^|\s)-p (\S+)", command)
            crate_dir = f"crates/{crate.group(1)}/" if crate else ""
            exact = re.search(r"--exact (\S+)$", command)
            test = re.search(r"--test (\S+)$", command)
            lib = re.search(r"--lib (\S+)$", command)
            script = re.fullmatch(r"python3 -I (\S+)", command)
            if command.startswith("cargo ") and not crate_dir:
                errors.append(f"cargo citation without -p: {command}")
            elif exact and crate_dir:
                problem = resolve_rust(rev, crate_dir, exact.group(1), final_fn=True)
                if problem:
                    errors.append(f"evidence test: {problem}")
            elif test and crate_dir:
                path = f"{crate_dir}tests/{test.group(1)}.rs"
                if not exists(rev, path):
                    errors.append(f"evidence test target missing: {path}")
            elif lib and crate_dir:
                problem = resolve_rust(rev, crate_dir, lib.group(1), final_fn=False)
                if problem:
                    errors.append(f"evidence lib filter: {problem}")
            elif script:
                if not exists(rev, script.group(1)):
                    errors.append(f"evidence script missing: {script.group(1)}")
            elif command.startswith("fuzz/"):
                if not exists(rev, command):
                    errors.append(f"fuzz target missing: {command}")
            elif re.fullmatch(r"[a-z0-9-]+", command) and "workflow" in line:
                if not exists(rev, f".github/workflows/{command}.yml"):
                    errors.append(f"workflow missing: .github/workflows/{command}.yml")
            else:
                errors.append(f"evidence citation in an unsupported form: {command}")
    return seen


def check_inventory(
    rev: str, found: dict[str, list[str]], errors: list[str]
) -> int:
    """Compares the dossier's citations with the versioned manifest read from the
    same revision as the dossier: no duplicates, nothing missing, nothing extra. A
    deleted row (or an emptied table) fails unless the manifest is changed in the
    same reviewable commit."""
    try:
        manifest = json.loads(show(rev, MANIFEST))
    except (subprocess.CalledProcessError, json.JSONDecodeError) as exc:
        errors.append(f"manifest unreadable: {MANIFEST}: {exc}")
        return 0
    if manifest.get("version") != MANIFEST_VERSION:
        errors.append(f"manifest version {manifest.get('version')!r}, expected {MANIFEST_VERSION}")
    for kind, items in found.items():
        required = manifest.get(kind)
        if not isinstance(required, list) or not all(isinstance(x, str) for x in required):
            errors.append(f"manifest: `{kind}` must be a list of strings")
            continue
        for label, values in (("manifest", required), ("dossier", items)):
            dupes = sorted({x for x in values if values.count(x) > 1})
            if dupes:
                errors.append(f"{label} {kind}: duplicate entries {dupes}")
        for missing in sorted(set(required) - set(items)):
            errors.append(f"dossier {kind}: required entry missing: {missing}")
        for extra in sorted(set(items) - set(required)):
            errors.append(f"dossier {kind}: entry not in manifest: {extra}")
    return MANIFEST_VERSION


def check_snapshot(dossier: str, snap: dict[str, str], errors: list[str]) -> None:
    table = section(dossier, "## 0. Review snapshot", "## 1. Scope")
    for label, key in (("Commit", "commit"), ("Tree", "tree"), ("SHA-256", "lock")):
        match = re.search(rf"^\|[^|]*{label}[^|]*\| `([0-9a-f]{{40,64}})` \|$", table, re.M)
        if not match:
            errors.append(f"section 0: no {label} row")
        elif match.group(1) != snap[key]:
            errors.append(f"section 0: {label} is {match.group(1)}, revision has {snap[key]}")
    expected = next(row for row in snapshot_table(snap).splitlines() if row.startswith("| Toolchain |"))
    rows = [row for row in table.splitlines() if row.startswith("| Toolchain |")]
    if rows != [expected]:
        errors.append(f"section 0: Toolchain row {rows!r}, revision has {expected!r}")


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
    found = {
        "vectors": check_vectors(args.rev, dossier, errors),
        "scope_files": check_scope(args.rev, dossier, errors),
        "evidence": check_evidence(args.rev, dossier, errors),
    }
    version = check_inventory(args.dossier_rev, found, errors)
    if args.require_snapshot:
        check_snapshot(dossier, snap, errors)
    print(
        f"\nchecked {len(found['vectors'])} vector hashes, {len(found['scope_files'])} scope files, "
        f"{len(found['evidence'])} evidence references against manifest v{version}"
        + (", section 0" if args.require_snapshot else "")
    )
    for error in errors:
        print(f"ERROR: {error}")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())

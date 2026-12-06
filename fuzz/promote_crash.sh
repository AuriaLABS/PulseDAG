#!/usr/bin/env bash
# Copy a crash input into fuzz/regressions/<target>/ under a descriptive name.
# Usage: fuzz/promote_crash.sh <target> <crash-file> <short-description>
set -euo pipefail
if [ $# -ne 3 ]; then
  echo "usage: $0 <target> <crash-file> <short-description>" >&2
  exit 2
fi
target=$1 crash=$2 description=$3
crash=$(realpath "$crash")
cd "$(dirname "$0")/.."
test -f "fuzz/fuzz_targets/${target}.rs" || { echo "unknown target: ${target}" >&2; exit 2; }
case "$description" in
  *[!a-z0-9-]*|'') echo "description must be lowercase letters, digits and dashes" >&2; exit 2 ;;
esac
hash=$(sha256sum "$crash" | cut -c1-16)
mkdir -p "fuzz/regressions/${target}"
dest="fuzz/regressions/${target}/${description}-${hash}"
cp "$crash" "$dest"
echo "promoted ${crash} -> ${dest}"
echo "next: fix the cause, then run fuzz/replay_regressions.sh ${target}"

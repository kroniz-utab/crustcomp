#!/usr/bin/env bash
# Run seedcrust's full test suite against THIS crustcomp checkout. See docs/agents/compat-gate.md.
# Usage: scripts/compat-gate.sh [seedcrust-dir]   (env: SEEDCRUST_DIR, COMPAT_BASE=origin/development)
# Exit: 0 pass or skipped, 1 seedcrust tests failed, 2 setup error.
set -u -o pipefail
REPO=$(git rev-parse --show-toplevel) || exit 2
SC=${1:-${SEEDCRUST_DIR:-$REPO/../seedcrust}}
BASE=${COMPAT_BASE:-origin/development}
[ -f "$SC/Cargo.toml" ] || { echo "compat-gate: seedcrust checkout not found at $SC (pass a path or set SEEDCRUST_DIR)"; exit 2; }
mb=$(git -C "$REPO" merge-base "$BASE" HEAD) || { echo "compat-gate: cannot resolve COMPAT_BASE=$BASE (git fetch, or set COMPAT_BASE)"; exit 2; }
# bins/ carries the only workspace crate now; untracked files count too.
changed=$( { git -C "$REPO" diff --name-only "$mb" -- bins Cargo.toml Cargo.lock; git -C "$REPO" ls-files -o --exclude-standard -- bins; } | head -1)
[ -z "$changed" ] && { echo "compat-gate: nothing under bins/ or Cargo.* changed vs $BASE; skipping"; exit 0; }

# seedcrust e2e prefers CRUSTCOMP_BIN over PATH/~/.local/bin, so test this checkout's binary, not a stale install.
cargo build -p crustcomp --bin crustcomp --manifest-path "$REPO/Cargo.toml" || { echo "compat-gate: crustcomp build failed"; exit 2; }
export CRUSTCOMP_BIN="${CARGO_TARGET_DIR:-$REPO/target}/debug/crustcomp"

# SDK crates live on crates.io now. Run on a stable temp copy of seedcrust so its
# old ../crustcomp/crates/* path dependencies can be rewritten without touching
# the checkout. A stable path keeps CARGO_MANIFEST_DIR embedded in cached test
# binaries valid across runs.
tmp="$REPO/target/compat-gate-work"
rm -rf "$tmp"
mkdir -p "$tmp/seedcrust"
# /tmp is a small tmpfs on some hosts; seedcrust e2e copies multiple 130MB stub
# binaries into TempDir, so keep test scratch space in /var/tmp. It must also be a short
# path: tests bind Unix sockets under it, and those paths are limited to 107 bytes.
TMPDIR=$(mktemp -d /var/tmp/ccg.XXXXXX) || { echo "compat-gate: cannot create a directory in /var/tmp"; exit 2; }
export TMPDIR
trap 'rm -rf "$tmp" "$TMPDIR"' EXIT
tar -C "$SC" --exclude=./target -cf - . | tar -C "$tmp/seedcrust" -xf -
python3 - "$tmp/seedcrust" <<'PY'
import re
import sys
from pathlib import Path

root = Path(sys.argv[1])
pattern = re.compile(
    r'^(\s*)([A-Za-z0-9_-]+)\s*=\s*\{\s*path\s*=\s*"[^"]*crustcomp/crates/([A-Za-z0-9_-]+)"\s*\}\s*$'
)
for manifest in root.rglob("Cargo.toml"):
    lines = manifest.read_text().splitlines(keepends=True)
    changed = False
    out = []
    for line in lines:
        m = pattern.match(line.rstrip("\n"))
        if m and m.group(2) == m.group(3):
            out.append(f'{m.group(1)}{m.group(2)} = "0.1.0"\n')
            changed = True
        else:
            out.append(line)
    if changed:
        manifest.write_text("".join(out))
PY
SC="$tmp/seedcrust"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$REPO/target/compat-seedcrust}"
# No --locked on purpose: dep changes in crustcomp must be allowed to update seedcrust's Cargo.lock.
(cd "$SC" && cargo test --workspace) || { echo "compat-gate: FAIL: seedcrust tests broke against $REPO"; exit 1; }
echo "compat-gate: PASS"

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
# Lane B lives in bins/, so both crates/ and bins/ trigger; untracked files count too.
changed=$( { git -C "$REPO" diff --name-only "$mb" -- crates bins Cargo.toml Cargo.lock; git -C "$REPO" ls-files -o --exclude-standard -- crates bins; } | head -1)
[ -z "$changed" ] && { echo "compat-gate: nothing under crates/ or bins/ changed vs $BASE; skipping"; exit 0; }

# seedcrust e2e prefers CRUSTCOMP_BIN over PATH/~/.local/bin, so test this checkout's binary, not a stale install.
cargo build -p crustcomp --bin crustcomp --manifest-path "$REPO/Cargo.toml" || { echo "compat-gate: crustcomp build failed"; exit 2; }
export CRUSTCOMP_BIN="${CARGO_TARGET_DIR:-$REPO/target}/debug/crustcomp"

# seedcrust path deps are ../crustcomp/...; in a worktree that would silently build a different crustcomp.
if [ "$(realpath "$SC/../crustcomp" 2>/dev/null)" != "$(realpath "$REPO")" ]; then
  tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
  ln -s "$REPO" "$tmp/crustcomp"; mkdir "$tmp/seedcrust"
  tar -C "$SC" --exclude=./target -cf - . | tar -C "$tmp/seedcrust" -xf -
  SC="$tmp/seedcrust"; export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$REPO/target/compat-seedcrust}"
fi
# No --locked on purpose: dep changes in crustcomp must be allowed to update seedcrust's Cargo.lock.
(cd "$SC" && cargo test --workspace) || { echo "compat-gate: FAIL: seedcrust tests broke against $REPO"; exit 1; }
echo "compat-gate: PASS"

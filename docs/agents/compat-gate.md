# seedcrust compat gate

Run before opening a PR that touches `crates/` or `bins/` (or `Cargo.toml`/`Cargo.lock`):

```bash
scripts/compat-gate.sh [path/to/seedcrust]    # default: $SEEDCRUST_DIR, else ../seedcrust
```

It builds this checkout's `crustcomp`, exports `CRUSTCOMP_BIN` to it, and runs `cargo test --workspace` in seedcrust. seedcrust's e2e tests otherwise use `$PATH` / `~/.local/bin/crustcomp`, i.e. a stale install.

- Exit `0`: tests passed, or nothing under `crates/`/`bins/`/`Cargo.*` differs from `COMPAT_BASE` (default `origin/development`; untracked files count) so the gate was skipped.
- Exit `1`: seedcrust tests failed. Exit `2`: setup error (seedcrust not found, unresolved `COMPAT_BASE`, build failed).
- Paste the final line of the output in the PR description.
- Not `--locked`: seedcrust's `Cargo.lock` may update. If seedcrust is the sibling `../crustcomp` layout, that lock change lands in your seedcrust checkout; `git checkout -- Cargo.lock` there afterwards.
- The script always runs on a temp copy of seedcrust and rewrites its old `../crustcomp/crates/*` path dependencies to the published crates.io versions, so seedcrust is never modified.
- Set `CARGO_TARGET_DIR` to keep builds out of `/tmp`; it is also used to locate the built binary.

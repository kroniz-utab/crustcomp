# CrustComP Agent Guidelines

## Agent skills

### Issue tracker

Issues and specs live as GitHub Issues via `gh`. See `docs/agents/issue-tracker.md`.

### Triage labels

Canonical 5-role triage vocabulary (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context layout (`GLOSSARY.md` and `docs/adr/` at repo root). See `docs/agents/domain.md`.

### Release versioning

Branch-staged SemVer (`x.y.z-dev`, `x.y.z-nightly`, `x.y.z` on `stable`). Merging to `stable` publishes the GitHub release from `CHANGELOG.md`. See `docs/agents/versioning.md`.

### Compat gate

Run `scripts/compat-gate.sh` before a PR touching `bins/` or `Cargo.toml`/`Cargo.lock`; it runs seedcrust's tests against this checkout. See `docs/agents/compat-gate.md`.

### Dependency footprint

SDK dependencies come from crates.io via `crustcomp-sdk`. See `docs/dependency-footprint.md` for the source map and crate-level bug ticket routing.

# Release Versioning

CrustComP versions are valid [Semantic Versioning](https://semver.org/), so any two can be compared:

```text
x.y.z[-<stage>[.<n>]]
```

| Branch | Format | Examples |
| :--- | :--- | :--- |
| `development` | `x.y.z-dev[.n]` | `0.1.0-dev`, `0.1.0-dev.2` |
| `nightly` | `x.y.z-nightly[.n]` | `0.1.0-nightly`, `0.1.0-nightly.2` |
| `stable` | `x.y.z` | `0.1.0` |

`n` counts further builds of the same version, starting at `2`. They sort as expected: `0.1.0-nightly` < `0.1.0-nightly.2` < `0.1.0`.

The earlier letter suffix (`0.1.4b-nightly`) is not valid SemVer and cannot be compared. Do not use it for new builds, including Plugins.

## Build & Cargo Notes

- Keep `[workspace.package].version` in `Cargo.toml` as plain `x.y.z` (and `CRUSTCOMP_API_VERSION` as `x.y.z`, so Plugin `crustcomp_api` checks stay valid).
- For `development` and `nightly` builds, pass `CRUSTCOMP_BUILD_VERSION=<x.y.z-stage.n>` at compile time (handled by `DISPLAY_VERSION` in `bins/crustcomp/src/main.rs`).
- For `stable` builds, leave `CRUSTCOMP_BUILD_VERSION` unset.

## Changelog

`CHANGELOG.md` has one `## [x.y.z]` entry per version. That entry is the message of the GitHub release, so write it for operators.

- Add to the entry in the same PR as the change. After a release, the first PR raises the version in `Cargo.toml` and opens the next entry.
- Use only the headings needed, in this order: **Breaking**, **Added**, **Changed**, **Fixed**, **Security**, **Known limitations**.
- CI fails when the version in `Cargo.toml` has no entry. Preview the full message with `scripts/release-notes.sh`.

## Publishing a Release

1. Check that `Cargo.toml` holds the new version and that its changelog entry is complete.
2. Promote `development` to `nightly`, then open a PR from `nightly` to `stable`.
3. Merge it. The `ci` workflow then tests, builds the static binary, creates the tag `vx.y.z` and publishes the GitHub release with the archive and its `.sha256`. It finishes by installing that release with `install.sh`.

If the tag already exists on another commit, the workflow publishes nothing and leaves a warning. A re-run for the same commit publishes nothing either, but checks the installation again. Nothing is published from `development` or `nightly`.

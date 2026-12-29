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

Merging a pull request into `stable` publishes. A maintainer does these steps; `vx.y.z` is the version in `Cargo.toml`.

1. **Version and changelog.** In a PR to `development`, check that `Cargo.toml` holds the new version (`x.y.z`, no suffix) and that its changelog entry is complete (`scripts/release-notes.sh` prints it). Run the [compat gate](compat-gate.md).
2. Check that the tag is free: `git ls-remote origin refs/tags/vx.y.z` prints nothing.
3. **Promotion.** Open a PR from `development` to `nightly` and merge it with a **merge commit** (not squash or rebase, so the branches keep a shared history). Then open a PR from `nightly` to `stable`.
4. **Merge.** When its CI is green and the [release checklist](../licensing/release-checklist.md) is ticked, merge it with a merge commit.
5. **CI publishes.** The `ci` run of the push to `stable` tests, builds the static binary, packs it and runs `scripts/publish-release.sh`. That creates the tag, reads it back, creates the release as a **draft**, downloads its assets, checks the checksum, the licence files and the version of the binary, and only then publishes it. A separate `install` job then installs the published release with `install.sh`. Check that the run is green.

`stable` accepts only pull requests with green checks, and a `v*` tag can be created but not moved or deleted.

### After a failure

The job is red and nothing is deleted automatically.

- **A passing fault** (network, GitHub): re-run the failed jobs of that run.
- **A draft is left.** It is not public, but everyone with write access sees it, and the job refuses to go on. Look at it, delete it by hand, then re-run:

  ```bash
  gh api repos/kroniz-utab/crustcomp/releases --jq '.[] | select(.draft)'
  gh api -X DELETE repos/kroniz-utab/crustcomp/releases/<id>
  ```

- **A fix in the code** needs a new PR to `development` and the same promotion. If the tag was already created, it stays on the old commit: raise the version and release that.

If the tag already exists on another commit, the workflow publishes nothing and leaves a warning. A re-run for the same commit publishes nothing either, but checks the installation again. Nothing is published from `development` or `nightly`.

## Plugins: a node on an earlier nightly

A Plugin release `x.y.z` is not an upgrade for a node that runs a higher or incomparable nightly, such as `0.1.4b-nightly` or another `0.1.x` nightly over `0.1.0`: `plugin upgrade` refuses it. Say this in the Plugin's release notes. The operator does this once for each such Plugin:

```bash
crustcomp plugin upgrade <plugin>@<marketplace> --allow-downgrade
crustcomp stop <plugin> && crustcomp start <plugin>
```

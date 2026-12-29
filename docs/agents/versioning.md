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

A maintainer does these steps. `vx.y.z` is the version in `Cargo.toml`.

1. In a PR to `development`, check that `Cargo.toml` holds the new version (`x.y.z`, no suffix), that its changelog entry is complete (`scripts/release-notes.sh` prints it) and that the [release checklist](../licensing/release-checklist.md) is ticked. Run the [compat gate](compat-gate.md).
2. Check that the tag is free: `git ls-remote origin refs/tags/vx.y.z` prints nothing.
3. Open a PR from `development` to `nightly` and merge it with a **merge commit** (not squash or rebase, so the branches keep a shared history).
4. Open a PR from `nightly` to `stable` and wait for its CI to pass. Do not merge it by hand.
5. In a clean checkout whose `origin` is `kroniz-utab/crustcomp`, with `gh` signed in with admin rights:

   ```bash
   scripts/release.sh <number of that PR> x.y.z
   ```

   The script:

   - changes nothing until `origin` is right, the rulesets `phase0-freeze-stable` and `phase0-freeze-release-tags` are both `active`, no release or draft exists for the tag and the checks of the PR are green;
   - disables both (the stable one only for the merge), merges, and waits for the CI run of the merge commit;
   - requires the tag on that commit, `isDraft=false` and exactly the archive and its `.sha256`;
   - **restores both rulesets when it ends, also after a failure**. If it prints `NOT RESTORED`, run the command it shows. If it got no chance to run (power loss, `kill -9`), check with `gh api repos/kroniz-utab/crustcomp/rulesets --jq '.[] | .name + " " + .enforcement'`.

The push to `stable` runs the `ci` workflow: it tests, builds the static binary and runs `scripts/publish-release.sh`. That creates the tag `vx.y.z`, reads it back, creates the release as a **draft**, downloads its assets, checks the checksum, the licence files and the version of the binary, and only then publishes it. It then installs the published release with `install.sh`.

**After a failure** the job is red. A draft may be left: it is not public, but everyone with write access sees it. Nothing is deleted automatically. Look at it, then delete it by hand:

```bash
gh api repos/kroniz-utab/crustcomp/releases --jq '.[] | select(.draft)'
gh api -X DELETE repos/kroniz-utab/crustcomp/releases/<id>
```

Fix the cause. For a passing fault, run `scripts/release.sh` again with the same arguments: it re-runs the failed jobs, provided the `test` and `package` jobs were green. A fix in the code needs a new PR to `development` and the same promotion; if the tag was already created, a maintainer has to decide about it first.

If the tag already exists on another commit, the workflow publishes nothing and leaves a warning. A re-run for the same commit publishes nothing either, but checks the installation again. Nothing is published from `development` or `nightly`.

## Plugins: a node on an earlier nightly

A Plugin release `x.y.z` is not an upgrade for a node that runs a higher or incomparable nightly, such as `0.1.4b-nightly` or another `0.1.x` nightly over `0.1.0`: `plugin upgrade` refuses it. Say this in the Plugin's release notes. The operator does this once for each such Plugin:

```bash
crustcomp plugin upgrade <plugin>@<marketplace> --allow-downgrade
crustcomp stop <plugin> && crustcomp start <plugin>
```

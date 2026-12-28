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
5. Run the block below as one script (`bash release.sh <number of that PR>`). It **disables the rulesets `phase0-freeze-stable` and `phase0-freeze-release-tags`**, which otherwise refuse the merge and the new tag, merges, waits for the release and **restores both, also when something fails**. It needs `gh` with admin rights on the repository.

   ```bash
   set -euo pipefail
   repo=kroniz-utab/crustcomp
   pr="$1"
   rulesets() { # active | disabled
       local name id
       for name in phase0-freeze-stable phase0-freeze-release-tags; do
           id="$(gh api "repos/$repo/rulesets" --jq ".[] | select(.name == \"$name\") | .id")"
           gh api -X PUT "repos/$repo/rulesets/$id" -f enforcement="$1" --jq '.name + " " + .enforcement'
       done
   }
   trap 'rulesets active' EXIT
   rulesets disabled
   gh pr merge "$pr" -R "$repo" --merge
   sha="$(gh pr view "$pr" -R "$repo" --json mergeCommit --jq .mergeCommit.oid)"
   run=""
   until [ -n "$run" ]; do
       sleep 5
       run="$(gh run list -R "$repo" --workflow ci --branch stable --commit "$sha" --json databaseId --jq '.[0].databaseId // ""')"
   done
   gh run watch "$run" -R "$repo" --exit-status
   gh release view "vx.y.z" -R "$repo" --json isDraft,assets --jq '.isDraft, .assets[].name'   # false and both files
   ```

   Replace `vx.y.z` with the new tag. If the script was killed before it could restore them, run the `rulesets` function with `active` by hand. Check with `gh api repos/kroniz-utab/crustcomp/rulesets --jq '.[] | .name + " " + .enforcement'`.

The push to `stable` runs the `ci` workflow: it tests, builds the static binary and runs `scripts/publish-release.sh`. That creates the release as a **draft**, downloads its assets back, checks the checksum, the licence files and the version of the binary, and only then publishes it, which creates the tag `vx.y.z`. It then installs the published release with `install.sh`.

**After a failure** the job is red and, when a check failed, a draft is left, which nobody else sees. Fix the cause. For a passing fault, lift the rulesets again as above and `gh run rerun <run> --failed`: the draft is replaced. A fix in the code needs a new PR to `development` and the same promotion.

If the tag already exists on another commit, the workflow publishes nothing and leaves a warning. A re-run for the same commit publishes nothing either, but checks the installation again. Nothing is published from `development` or `nightly`.

## Plugins: a node on an earlier nightly

A Plugin release `x.y.z` is not an upgrade for a node that runs a higher or incomparable nightly, such as `0.1.4b-nightly` or another `0.1.x` nightly over `0.1.0`: `plugin upgrade` refuses it. Say this in the Plugin's release notes. The operator does this once for each such Plugin:

```bash
crustcomp plugin upgrade <plugin>@<marketplace> --allow-downgrade
crustcomp stop <plugin> && crustcomp start <plugin>
```

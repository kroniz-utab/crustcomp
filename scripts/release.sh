#!/usr/bin/env bash
# Release crustcomp: merge the stable pull request and wait for CI to publish it.
# Usage: scripts/release.sh <pr-number> <version>. See docs/agents/versioning.md.
set -euo pipefail
shopt -s inherit_errexit

repo=kroniz-utab/crustcomp

die() {
    echo "release: $*" >&2
    exit 1
}

check_origin() {
    local fetch push url
    fetch="$(git remote get-url --all origin)"
    push="$(git remote get-url --push --all origin)"
    [ -n "$fetch" ] && [ -n "$push" ] || die "origin has no URL"
    for url in $fetch $push; do
        case "${url%.git}" in
            "https://github.com/$repo" | "git@github.com:$repo" | "ssh://git@github.com/$repo") ;;
            *) die "origin is $url, not $repo" ;;
        esac
    done
}

ruleset_id() { # name, looked up in $rulesets
    local id
    id="$(awk -F'\t' -v name="$1" '$1 == name { print $2 }' <<<"$rulesets")"
    [[ $id =~ ^[0-9]+$ ]] || die "no ruleset $1"
    echo "$id"
}
enforce() { gh api -X PUT "repos/$repo/rulesets/$1" -f enforcement="$2" >/dev/null; }
enforcement() { gh api "repos/$repo/rulesets/$1" --jq .enforcement; }

# Runs on every exit once both rulesets were seen active.
restore() {
    local code=$? id now failed=0
    trap '' INT TERM
    set +e
    for id in "$stable_id" "$tag_id"; do
        enforce "$id" active
        now="$(enforcement "$id")"
        if [ "$now" != active ]; then
            echo "release: ruleset $id is NOT RESTORED. Run: gh api -X PUT repos/$repo/rulesets/$id -f enforcement=active" >&2
            failed=1
        fi
    done
    if [ "$code" = 0 ]; then code=$failed; fi
    exit "$code"
}

releases() { # "id<TAB>draft" for each release of the tag, drafts too
    local all
    all="$(gh api --paginate "repos/$repo/releases?per_page=100" --jq '.[] | [.id, .tag_name, .draft] | @tsv')"
    awk -F'\t' -v tag="$tag" '$2 == tag { print $1 "\t" $3 }' <<<"$all"
}

remote_tag() { # the commit of the tag on origin, empty when there is no tag
    local refs
    refs="$(git ls-remote origin "refs/tags/$tag" "refs/tags/$tag^{}")"
    awk '$2 ~ /\^\{\}$/ { peeled = $1; next } { plain = $1 } END { print peeled ? peeled : plain }' <<<"$refs"
}

pr_field() { gh pr view "$pr" -R "$repo" --json "$1" --jq "$2"; }

check_version() { # commit
    local manifest
    manifest="$(git show "$1:Cargo.toml")"
    grep -qxF "version = \"$version\"" <<<"$manifest" || die "Cargo.toml of $1 is not at $version"
}

find_run() { # commit: sets $run to its push run on stable
    local i
    for ((i = 0; i < 60; i++)); do
        run="$(gh run list -R "$repo" --workflow ci --branch stable --event push --commit "$1" \
            --json databaseId --jq '.[0].databaseId // ""')"
        [ -z "$run" ] || return 0
        sleep 5
    done
    die "no CI run for $1"
}

run_state() { gh run view "$run" -R "$repo" --json attempt,status,conclusion --jq '"\(.attempt) \(.status) \(.conclusion)"'; }

wait_run() { # attempt: the run must end green in a later attempt
    local state attempt status conclusion i
    for ((i = 0; i < 360; i++)); do
        state="$(run_state)"
        read -r attempt status conclusion <<<"$state"
        if ((attempt > $1)) && [ "$status" = completed ]; then
            [ "$conclusion" = success ] || die "CI run $run is not green"
            return
        fi
        sleep 10
    done
    die "gave up waiting for CI run $run"
}

main() {
    [ $# = 2 ] || die "usage: scripts/release.sh <pr-number> <version>"
    pr=$1 version=$2 tag="v$2"
    local name="crustcomp-$2-x86_64-unknown-linux-musl.tar.gz"
    local state base head sha found tagged dirty line id draft back jobs before=0 status conclusion

    # Nothing is changed until all of this holds.
    check_origin
    rulesets="$(gh api "repos/$repo/rulesets" --jq '.[] | [.name, .id] | @tsv')"
    stable_id="$(ruleset_id phase0-freeze-stable)"
    tag_id="$(ruleset_id phase0-freeze-release-tags)"
    for id in "$stable_id" "$tag_id"; do
        state="$(enforcement "$id")"
        [ "$state" = active ] || die "ruleset $id is '$state', not active"
    done
    dirty="$(git status --porcelain)"
    [ -z "$dirty" ] || die "the checkout is not clean"
    found="$(releases)"
    case "$found" in
        "") ;;
        *true*) die "a draft for $tag exists. Look: gh api repos/$repo/releases --jq '.[] | select(.draft)'. Delete it by hand: gh api -X DELETE repos/$repo/releases/<id>" ;;
        *) die "$tag is already published" ;;
    esac
    tagged="$(remote_tag)"
    state="$(pr_field state .state)"
    base="$(pr_field baseRefName .baseRefName)"
    [ "$base" = stable ] || die "pull request $pr does not target stable"
    git fetch origin
    case "$state" in
        OPEN)
            [ -z "$tagged" ] || die "$tag already exists on $tagged"
            head="$(pr_field headRefOid .headRefOid)"
            check_version "$head"
            gh pr checks "$pr" -R "$repo"
            ;;
        MERGED)
            # An earlier run of the release failed: its test and package jobs must be green.
            sha="$(pr_field mergeCommit .mergeCommit.oid)"
            check_version "$sha"
            [ -z "$tagged" ] || [ "$tagged" = "$sha" ] || die "$tag is on $tagged, not on $sha"
            find_run "$sha"
            line="$(run_state)"
            read -r before status conclusion <<<"$line"
            [ "$status" = completed ] && [ "$conclusion" != success ] || die "CI run $run is '$status $conclusion': nothing to re-run"
            jobs="$(gh run view "$run" -R "$repo" --json jobs \
                --jq '[.jobs[] | select((.name == "test" or .name == "package") and .conclusion == "success")] | length')"
            [ "$jobs" = 2 ] || die "the test and package jobs of run $run are not both green"
            ;;
        *) die "pull request $pr is $state" ;;
    esac

    trap restore EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM

    # The CI run creates the tag, so the tag ruleset stays disabled until it ends.
    enforce "$tag_id" disabled
    if [ "$state" = OPEN ]; then
        enforce "$stable_id" disabled
        gh pr merge "$pr" -R "$repo" --merge --match-head-commit "$head"
        enforce "$stable_id" active
        sha="$(pr_field mergeCommit .mergeCommit.oid)"
        find_run "$sha"
    else
        gh run rerun "$run" -R "$repo" --failed
    fi
    wait_run "$before"

    tagged="$(remote_tag)"
    [ "$tagged" = "$sha" ] || die "$tag on origin is '$tagged', not $sha"
    line="$(releases)"
    IFS=$'\t' read -r id draft <<<"$line"
    [[ $id =~ ^[0-9]+$ && $draft = false && $line != *$'\n'* ]] || die "no published release for $tag"
    back="$(gh api "repos/$repo/releases/$id" --jq '.draft, ([.assets[].name] | sort | .[])')"
    [ "$back" = $'false\n'"$name"$'\n'"$name.sha256" ] || die "release $id reads back as: $back"
    echo "published $tag from $sha"
}

main "$@"

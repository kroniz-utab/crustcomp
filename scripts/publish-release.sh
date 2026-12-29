#!/usr/bin/env bash
# The release job: tag $GITHUB_SHA, create a draft release from dist/, download the assets back,
# check them and only then publish. See docs/agents/versioning.md.
# Env: TAG (vx.y.z), GITHUB_SHA, GH_TOKEN, GITHUB_OUTPUT. Writes published=true when TAG is
# published from GITHUB_SHA.
set -euo pipefail
shopt -s inherit_errexit
: "${TAG:?}" "${GITHUB_SHA:?}" "${GITHUB_OUTPUT:?}"

repo=kroniz-utab/crustcomp
tag=$TAG
version=${TAG#v}
name="crustcomp-$version-x86_64-unknown-linux-musl"

die() {
    echo "publish-release: $*" >&2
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

check_origin
tagged="$(remote_tag)"
if [ -n "$tagged" ] && [ "$tagged" != "$GITHUB_SHA" ]; then
    echo "::warning::$tag already exists, nothing published. Raise the version in Cargo.toml to release."
    exit 0
fi
# The assets of the release, downloaded back: checksum, licence files and the binary's version.
check_assets() {
    check="$(mktemp -d)"
    trap 'rm -rf "$check"' EXIT
    gh release download "$tag" -R "$repo" --dir "$check"
    (cd "$check" && sha256sum -c "$name.tar.gz.sha256")
    tar -xzf "$check/$name.tar.gz" -C "$check"
    for file in LICENSE NOTICE THIRD-PARTY-LICENSES.txt; do
        test -s "$check/$name/$file" || die "$file is missing or empty in the archive"
    done
    # Downloaded code does not get the token.
    back="$(env -u GH_TOKEN -u GITHUB_TOKEN "$check/$name/crustcomp" version)"
    [ "$back" = "crustcomp $version" ] || die "the binary says '$back', not 'crustcomp $version'"
}

check_published() { # release id
    local back
    back="$(gh api "repos/$repo/releases/$1" --jq '.draft, ([.assets[].name] | sort | .[])')"
    [ "$back" = $'false\n'"$name.tar.gz"$'\n'"$name.tar.gz.sha256" ] || die "release $1 reads back as: $back"
    echo "published=true" >>"$GITHUB_OUTPUT"
}

found="$(releases)"
case "$found" in
    "") ;;
    *true*) die "a draft for $tag exists; nothing was deleted. Look: gh api repos/$repo/releases --jq '.[] | select(.draft)'. Delete it by hand: gh api -X DELETE repos/$repo/releases/<id>, then re-run this job." ;;
    *)
        [ "$tagged" = "$GITHUB_SHA" ] || die "$tag has a release but no tag"
        # A re-run of the release: check it all again, or a failed check would turn green.
        IFS=$'\t' read -r id draft <<<"$found"
        [[ $id =~ ^[0-9]+$ && $draft = false && $found != *$'\n'* ]] || die "expected one release for $tag"
        check_assets
        check_published "$id"
        exit 0
        ;;
esac

scripts/release-notes.sh >notes.md
if [ -z "$tagged" ]; then
    gh api -X POST "repos/$repo/git/refs" -f ref="refs/tags/$tag" -f sha="$GITHUB_SHA" >/dev/null
fi
tagged="$(remote_tag)"
[ "$tagged" = "$GITHUB_SHA" ] || die "$tag on origin is '$tagged', not $GITHUB_SHA"

gh release create "$tag" -R "$repo" --draft --verify-tag --title "CrustComP $tag" --notes-file notes.md \
    "dist/$name.tar.gz" "dist/$name.tar.gz.sha256"
line="$(releases)"
IFS=$'\t' read -r id draft <<<"$line"
[[ $id =~ ^[0-9]+$ && $draft = true && $line != *$'\n'* ]] || die "expected one draft for $tag"

check_assets
gh api -X PATCH "repos/$repo/releases/$id" -F draft=false >/dev/null
check_published "$id"

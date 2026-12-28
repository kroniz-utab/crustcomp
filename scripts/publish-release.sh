#!/usr/bin/env bash
# Publish the GitHub release TAG from dist/: create a draft, download its assets back, check
# them, and only then publish. A failed check leaves the draft. See docs/agents/versioning.md.
# Env: TAG (vx.y.z), GITHUB_SHA, GH_TOKEN, GITHUB_OUTPUT. Writes published=true when TAG is
# published from GITHUB_SHA.
set -euo pipefail
: "${TAG:?}" "${GITHUB_SHA:?}" "${GITHUB_OUTPUT:?}"
name="crustcomp-${TAG#v}-x86_64-unknown-linux-musl"

tagged="$(git ls-remote origin "refs/tags/${TAG}" | cut -f 1)"
if [ -n "${tagged}" ] && [ "${tagged}" != "${GITHUB_SHA}" ]; then
    echo "::warning::${TAG} already exists, nothing published. Raise the version in Cargo.toml to release."
    exit 0
fi

# Empty when there is no release for the tag.
draft="$(gh release view "${TAG}" --json isDraft --jq .isDraft 2>/dev/null || true)"
if [ "${draft}" = "false" ]; then
    # A re-run of the release: check the install again, or a failed check would turn green.
    echo "published=true" >>"${GITHUB_OUTPUT}"
    exit 0
elif [ "${draft}" = "true" ]; then
    # Left by a failed run. Never published, so start again.
    gh release delete "${TAG}" --yes
fi

scripts/release-notes.sh >notes.md
gh release create "${TAG}" "dist/${name}.tar.gz" "dist/${name}.tar.gz.sha256" --draft \
    --target "${GITHUB_SHA}" --title "CrustComP ${TAG}" --notes-file notes.md

check="$(mktemp -d)"
trap 'rm -rf "${check}"' EXIT
gh release download "${TAG}" --dir "${check}"
(cd "${check}" && sha256sum -c "${name}.tar.gz.sha256")
tar -xzf "${check}/${name}.tar.gz" -C "${check}"
for file in LICENSE NOTICE THIRD-PARTY-LICENSES.txt; do
    test -s "${check}/${name}/${file}" || {
        echo "publish-release: ${file} is missing or empty in the archive" >&2
        exit 1
    }
done
version="$("${check}/${name}/crustcomp" version)"
[ "${version}" = "crustcomp ${TAG#v}" ] || {
    echo "publish-release: the binary says '${version}', not 'crustcomp ${TAG#v}'" >&2
    exit 1
}

gh release edit "${TAG}" --draft=false
echo "published=true" >>"${GITHUB_OUTPUT}"

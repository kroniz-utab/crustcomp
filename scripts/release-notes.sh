#!/usr/bin/env bash
# Print the GitHub release message for a version from CHANGELOG.md. See docs/agents/versioning.md.
# Usage: scripts/release-notes.sh [version]   (default: the workspace version in Cargo.toml)
# Exit: 1 when CHANGELOG.md has no entry, or an empty one, for that version.
set -euo pipefail
cd "$(dirname "$0")/.."
version="${1:-$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)}"
repo_url="https://github.com/kroniz-utab/crustcomp"
asset="crustcomp-${version}-x86_64-unknown-linux-musl.tar.gz"

# The entry runs from its "## [version]" heading to the next "## " heading.
entry="$(awk -v head="## [${version}]" '
    /^## / { on = (index($0, head) == 1); next }
    on { print }
' CHANGELOG.md)"
if ! grep -q '^- ' <<<"${entry}"; then
    echo "release-notes: CHANGELOG.md has no entry for ${version}; add a '## [${version}]' section" >&2
    exit 1
fi

cat <<EOF
${entry}

## Install

\`\`\`bash
curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/v${version}/install.sh | bash -s -- --version v${version}
\`\`\`

## Verify a manual download

\`\`\`bash
sha256sum -c ${asset}.sha256
\`\`\`

Static binary for Linux \`x86_64\`. See the [installation guide](${repo_url}/blob/v${version}/docs/guides/01-installation.md) and the [full changelog](${repo_url}/blob/v${version}/CHANGELOG.md).
EOF

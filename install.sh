#!/usr/bin/env bash
set -euo pipefail

# CrustComP one-line installer for Linux x86_64.
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/stable/install.sh | bash
#   curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/development/install.sh | bash -s -- --branch development
#   curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/stable/install.sh | sudo bash -s -- --system

REPO="kroniz-utab/crustcomp"
GITHUB_URL="https://github.com/${REPO}"
GITHUB_API_URL="https://api.github.com/repos/${REPO}"

# cloud-init and similar tools run scripts without HOME; bash then finds ~ in the account database.
[ -n "${HOME:-}" ] || export HOME="$(unset HOME; echo ~)"

BRANCH="${CRUSTCOMP_BRANCH:-stable}"
VERSION="${CRUSTCOMP_VERSION:-}"
CRUSTCOMP_ROOT_DIR="${CRUSTCOMP_ROOT:-${HOME}/.crustcomp}"
FROM_SOURCE=0
SOURCE_DIR="${CRUSTCOMP_SRC_DIR:-}"
if [ -n "${SOURCE_DIR}" ]; then
    FROM_SOURCE=1
fi
NO_INIT=0
NO_MODIFY_PATH=0
NO_RUSTUP=0
SYSTEM=0
PATH_FLAGS=0
SERVICE_USER="crustcomp"
SYSTEM_ROOT="/var/lib/crustcomp"

if [ "$(id -u)" -eq 0 ]; then
    DEFAULT_BIN_DIR="/usr/local/bin"
else
    DEFAULT_BIN_DIR="${HOME}/.local/bin"
fi
BIN_DIR="${CRUSTCOMP_BIN_DIR:-${DEFAULT_BIN_DIR}}"

usage() {
    cat <<'EOF'
CrustComP Installer

Options:
  --system              Install as a system service (root, systemd): user crustcomp, root /var/lib/crustcomp,
                        binary in /usr/local/bin and the unit; starts nothing. Not with --root or --bin-dir
  --branch <name>       Git branch to build from source (default: stable; skips /releases/latest unless stable or --version)
  --version <tag>       Install a specific release tag (falls back to source tag if unavailable)
  --from-source         Skip release check and build directly from source (honors CRUSTCOMP_BUILD_VERSION)
  --source-dir <path>   Build and install from an existing local crustcomp checkout
  --root <path>         Target $CRUSTCOMP_ROOT directory (default: ~/.crustcomp)
  --bin-dir <path>      Target directory for the crustcomp command (default: ~/.local/bin, or /usr/local/bin as root)
  --no-init             Skip running `crustcomp init` after install
  --no-modify-path      Do not append $BIN_DIR to shell profile files when missing from PATH
  --no-rustup           Do not install Rust automatically if cargo is missing
  -h, --help            Show this help message
EOF
}

log() {
    printf '[crustcomp-install] %s\n' "$*"
}

die() {
    printf '[crustcomp-install] error: %s\n' "$*" >&2
    exit 1
}

need_cmd() {
    command -v "$1" >/dev/null 2>&1 || die "required command '$1' not found"
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --branch)
            [ "$#" -ge 2 ] || die "--branch requires an argument"
            BRANCH="$2"
            shift 2
            ;;
        --version)
            [ "$#" -ge 2 ] || die "--version requires an argument"
            VERSION="$2"
            shift 2
            ;;
        --from-source)
            FROM_SOURCE=1
            shift
            ;;
        --source-dir)
            [ "$#" -ge 2 ] || die "--source-dir requires an argument"
            SOURCE_DIR="$2"
            FROM_SOURCE=1
            shift 2
            ;;
        --root)
            [ "$#" -ge 2 ] || die "--root requires an argument"
            CRUSTCOMP_ROOT_DIR="$2"
            PATH_FLAGS=1
            shift 2
            ;;
        --bin-dir)
            [ "$#" -ge 2 ] || die "--bin-dir requires an argument"
            BIN_DIR="$2"
            PATH_FLAGS=1
            shift 2
            ;;
        --system)
            SYSTEM=1
            shift
            ;;
        --no-init)
            NO_INIT=1
            shift
            ;;
        --no-modify-path)
            NO_MODIFY_PATH=1
            shift
            ;;
        --no-rustup)
            NO_RUSTUP=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            die "unknown argument: $1 (run with --help for usage)"
            ;;
    esac
done

OS="$(uname -s)"
ARCH="$(uname -m)"
if [ "${OS}" != "Linux" ]; then
    die "unsupported OS '${OS}'; CrustComP currently supports Linux x86_64"
fi
case "${ARCH}" in
    x86_64|amd64)
        TARGET_TRIPLE="x86_64-unknown-linux-musl"
        ;;
    *)
        die "unsupported architecture '${ARCH}'; CrustComP currently supports Linux x86_64"
        ;;
esac

need_cmd curl
need_cmd tar

# Every check that can fail runs here, before the first change to the host.
if [ "${SYSTEM}" -eq 1 ]; then
    [ "${PATH_FLAGS}" -eq 0 ] \
        || die "--system cannot be combined with --root or --bin-dir; it uses ${SYSTEM_ROOT} and /usr/local/bin"
    [ "$(id -u)" -eq 0 ] || die "--system must run as root: ... | sudo bash -s -- --system"
    [ -d /run/systemd/system ] && command -v systemctl >/dev/null 2>&1 \
        || die "--system needs a running systemd; without it, install without --system"
    CRUSTCOMP_ROOT_DIR="${SYSTEM_ROOT}"
    BIN_DIR="/usr/local/bin"
    # `su` without a login shell can leave the account tools out of PATH.
    PATH="${PATH}:/usr/sbin:/sbin"
    if ! command -v useradd >/dev/null 2>&1; then
        need_cmd addgroup
        need_cmd adduser
    fi
    [ "${NO_INIT}" -eq 1 ] || need_cmd su
    if id -u "${SERVICE_USER}" >/dev/null 2>&1; then
        getent group "${SERVICE_USER}" >/dev/null \
            || die "user ${SERVICE_USER} exists but group ${SERVICE_USER} does not; create the group first"
    fi
    if [ -e "${SYSTEM_ROOT}" ] || [ -L "${SYSTEM_ROOT}" ]; then
        [ -d "${SYSTEM_ROOT}" ] || die "${SYSTEM_ROOT} is not a directory"
        [ "$(stat -Lc %U "${SYSTEM_ROOT}")" = "${SERVICE_USER}" ] \
            || die "${SYSTEM_ROOT} does not belong to ${SERVICE_USER}; create that system user and group if they are missing, run 'chown -R ${SERVICE_USER}:${SERVICE_USER} ${SYSTEM_ROOT}', then run this again"
    fi
elif [ -e "${CRUSTCOMP_ROOT_DIR}" ] && [ ! -O "${CRUSTCOMP_ROOT_DIR}" ]; then
    hint="run this as that user, or choose another --root"
    if [ "${CRUSTCOMP_ROOT_DIR%/}" = "${SYSTEM_ROOT}" ]; then
        hint="for a system install use: ... | sudo bash -s -- --system"
    fi
    die "${CRUSTCOMP_ROOT_DIR} is owned by $(stat -Lc %U "${CRUSTCOMP_ROOT_DIR}"); ${hint}"
fi

WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/crustcomp-install.XXXXXX")"
cleanup() {
    rm -rf "${WORK_DIR}"
}
trap cleanup EXIT

curl_https() {
    curl -fsSL --proto '=https' --proto-redir '=https' --connect-timeout 15 "$@"
}

resolve_github_token() {
    if [ -n "${CRUSTCOMP_GITHUB_TOKEN:-}" ]; then
        printf '%s' "${CRUSTCOMP_GITHUB_TOKEN}"
    elif [ -n "${GITHUB_TOKEN:-}" ]; then
        printf '%s' "${GITHUB_TOKEN}"
    elif [ -n "${GH_TOKEN:-}" ]; then
        printf '%s' "${GH_TOKEN}"
    elif command -v gh >/dev/null 2>&1; then
        gh auth token 2>/dev/null || true
    fi
}

curl_github() {
    token="$(resolve_github_token)"
    if [ -n "${token}" ]; then
        curl_https -H "Authorization: Bearer ${token}" "$@"
    else
        curl_https "$@"
    fi
}

install_binary_atomic() {
    src_bin="$1"
    dest_bin="$2"
    dest_dir="$(dirname "${dest_bin}")"
    mkdir -p "${dest_dir}"
    tmp_dest="$(mktemp "${dest_dir}/.crustcomp.XXXXXX")"
    cp "${src_bin}" "${tmp_dest}"
    chmod 0755 "${tmp_dest}"
    mv -f "${tmp_dest}" "${dest_bin}"

    notices="${dest_bin}.THIRD-PARTY-LICENSES.txt"
    if [ -n "${STAGED_NOTICES}" ]; then
        tmp_dest="$(mktemp "${dest_dir}/.crustcomp.XXXXXX")"
        cp "${STAGED_NOTICES}" "${tmp_dest}"
        chmod 0644 "${tmp_dest}"
        mv -f "${tmp_dest}" "${notices}"
    else
        # Source builds and older archives have none; do not keep those of another build.
        rm -f "${notices}"
    fi
}

ensure_cargo() {
    # First, so that a missing linker does not leave a new Rust toolchain behind.
    if ! command -v cc >/dev/null 2>&1 && ! command -v gcc >/dev/null 2>&1 && ! command -v clang >/dev/null 2>&1; then
        die "no C linker (cc/gcc/clang) found; install build-essential (Debian/Ubuntu) or gcc (RHEL/Fedora)"
    fi

    if [ -f "${HOME}/.cargo/env" ]; then
        # shellcheck source=/dev/null
        . "${HOME}/.cargo/env"
    fi

    if ! command -v cargo >/dev/null 2>&1; then
        if [ "${NO_RUSTUP}" -eq 1 ]; then
            die "cargo not found and --no-rustup was specified; install Rust from https://rustup.rs first"
        fi
        log "cargo not found; installing minimal Rust toolchain via rustup..."
        curl_https https://sh.rustup.rs | sh -s -- -y --profile minimal
        if [ -f "${HOME}/.cargo/env" ]; then
            # shellcheck source=/dev/null
            . "${HOME}/.cargo/env"
        fi
        command -v cargo >/dev/null 2>&1 || die "rustup finished but cargo is still not in PATH"
    fi
}

try_install_release() {
    tag="${VERSION}"
    if [ -z "${tag}" ]; then
        release_json="$(curl_github -H 'Accept: application/vnd.github+json' "${GITHUB_API_URL}/releases/latest" 2>/dev/null || true)"
        if [ -n "${release_json}" ]; then
            tag="$(printf '%s\n' "${release_json}" | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)"
        fi
    fi

    [ -n "${tag}" ] || return 1

    asset_versions=("${tag}")
    stripped_tag="${tag#v}"
    if [ "${stripped_tag}" != "${tag}" ] && [ -n "${stripped_tag}" ]; then
        asset_versions+=("${stripped_tag}")
    fi

    asset=""
    asset_url=""
    sha_url=""
    archive_path=""
    found_asset=0
    log "checking prebuilt release ${tag} (${TARGET_TRIPLE})..."
    for asset_ver in "${asset_versions[@]}"; do
        candidate_asset="crustcomp-${asset_ver}-${TARGET_TRIPLE}.tar.gz"
        candidate_url="${GITHUB_URL}/releases/download/${tag}/${candidate_asset}"
        candidate_path="${WORK_DIR}/${candidate_asset}"
        if curl_github "${candidate_url}" -o "${candidate_path}" 2>/dev/null; then
            asset="${candidate_asset}"
            asset_url="${candidate_url}"
            sha_url="${asset_url}.sha256"
            archive_path="${candidate_path}"
            found_asset=1
            break
        fi
    done
    [ "${found_asset}" -eq 1 ] || return 1

    command -v sha256sum >/dev/null 2>&1 \
        || die "sha256sum not found, cannot verify ${asset}; install it, or build from source with --from-source"
    curl_github "${sha_url}" -o "${archive_path}.sha256" 2>/dev/null \
        || die "could not download ${asset}.sha256, cannot verify ${asset}; retry, or build from source with --from-source"
    # Compare here instead of `sha256sum -c`, which checks whatever file the .sha256 names.
    expected_sha="$(awk 'NR == 1 { print $1 }' "${archive_path}.sha256")"
    actual_sha="$(sha256sum "${archive_path}" | awk '{ print $1 }')"
    [ -n "${actual_sha}" ] && [ "${actual_sha}" = "${expected_sha}" ] \
        || die "SHA-256 checksum verification failed for ${asset}"

    extract_dir="${WORK_DIR}/release"
    mkdir -p "${extract_dir}"
    tar -xzf "${archive_path}" -C "${extract_dir}" || return 1
    found_bin="$(find "${extract_dir}" -type f -name crustcomp -perm -100 | head -n 1 || true)"
    [ -n "${found_bin}" ] || return 1

    STAGED_BIN="${found_bin}"
    # Older or custom archives may omit the notices file.
    if [ -f "$(dirname "${found_bin}")/THIRD-PARTY-LICENSES.txt" ]; then
        STAGED_NOTICES="$(dirname "${found_bin}")/THIRD-PARTY-LICENSES.txt"
    fi
    log "downloaded prebuilt crustcomp ${tag}"
    return 0
}

read_workspace_version() {
    manifest_path="$1"
    awk '
        /^\[workspace\.package\]/ { in_ws=1; next }
        /^\[/ { in_ws=0 }
        in_ws && /^[ \t]*version[ \t]*=/ {
            gsub(/.*=[ \t]*"/, "", $0)
            gsub(/".*/, "", $0)
            print $0
            exit
        }
    ' "${manifest_path}"
}

resolve_build_version() {
    src_manifest="$1/Cargo.toml"
    if [ -n "${CRUSTCOMP_BUILD_VERSION:-}" ]; then
        printf '%s' "${CRUSTCOMP_BUILD_VERSION}"
        return 0
    fi
    if [ -n "${VERSION}" ]; then
        printf '%s' "${VERSION#v}"
        return 0
    fi
    base_version="$(read_workspace_version "${src_manifest}")"
    case "${BRANCH}" in
        development)
            if [ -n "${base_version}" ]; then
                printf '%s-dev' "${base_version}"
            fi
            ;;
        nightly)
            if [ -n "${base_version}" ]; then
                printf '%s-nightly' "${base_version}"
            fi
            ;;
        stable|*)
            ;;
    esac
}

should_try_release() {
    [ "${FROM_SOURCE}" -eq 0 ] && { [ -n "${VERSION}" ] || [ "${BRANCH}" = "stable" ]; }
}

build_from_source() {
    ensure_cargo

    if [ -n "${SOURCE_DIR}" ]; then
        [ -f "${SOURCE_DIR}/Cargo.toml" ] || die "invalid --source-dir '${SOURCE_DIR}': Cargo.toml not found"
        src_root="${SOURCE_DIR}"
        log "building crustcomp from local source ${src_root}..."
    else
        if [ -n "${VERSION}" ]; then
            ref="${VERSION}"
            tarball_url="${GITHUB_URL}/archive/refs/tags/${VERSION}.tar.gz"
            api_tarball_url="${GITHUB_API_URL}/tarball/refs/tags/${VERSION}"
            ref_label="tag ${VERSION}"
        else
            ref="${BRANCH}"
            tarball_url="${GITHUB_URL}/archive/refs/heads/${BRANCH}.tar.gz"
            api_tarball_url="${GITHUB_API_URL}/tarball/refs/heads/${BRANCH}"
            ref_label="branch ${BRANCH}"
        fi
        src_tar="${WORK_DIR}/crustcomp-src.tar.gz"
        src_extract="${WORK_DIR}/src"
        mkdir -p "${src_extract}"
        log "downloading source archive (${ref_label}) from ${GITHUB_URL}..."
        token="$(resolve_github_token)"
        downloaded=0
        if [ -n "${token}" ] && curl_github -H 'Accept: application/vnd.github+json' "${api_tarball_url}" -o "${src_tar}" 2>/dev/null; then
            downloaded=1
        elif curl_https "${tarball_url}" -o "${src_tar}" 2>/dev/null; then
            downloaded=1
        fi

        if [ "${downloaded}" -eq 1 ]; then
            tar -xzf "${src_tar}" -C "${src_extract}"
            src_root="$(find "${src_extract}" -mindepth 1 -maxdepth 1 -type d | head -n 1)"
        elif command -v git >/dev/null 2>&1; then
            log "archive download unavailable (private repo?); cloning ${ref_label} via git..."
            git_dir="${WORK_DIR}/repo"
            if ! git clone --depth 1 --branch "${ref}" "${GITHUB_URL}.git" "${git_dir}" 2>/dev/null; then
                git clone --depth 1 --branch "${ref}" "git@github.com:${REPO}.git" "${git_dir}"
            fi
            src_root="${git_dir}"
        else
            die "failed to download ${tarball_url} (if the repo is private, export GITHUB_TOKEN/GH_TOKEN or install gh/git)"
        fi
        [ -n "${src_root}" ] && [ -f "${src_root}/Cargo.toml" ] || die "source checkout did not contain Cargo.toml"
        log "building crustcomp (release)..."
    fi

    target_dir="${CARGO_TARGET_DIR:-}"
    if [ -z "${SOURCE_DIR}" ] && [ -z "${target_dir}" ]; then
        target_dir="${WORK_DIR}/target"
    fi

    build_version="$(resolve_build_version "${src_root}")"
    cargo_env=()
    if [ -n "${target_dir}" ]; then
        cargo_env+=("CARGO_TARGET_DIR=${target_dir}")
        STAGED_BIN="${target_dir}/release/crustcomp"
    else
        STAGED_BIN="${src_root}/target/release/crustcomp"
    fi
    if [ -n "${build_version}" ]; then
        cargo_env+=("CRUSTCOMP_BUILD_VERSION=${build_version}")
        env ${cargo_env[@]+"${cargo_env[@]}"} cargo build --release --locked --bin crustcomp --manifest-path "${src_root}/Cargo.toml"
    else
        env -u CRUSTCOMP_BUILD_VERSION ${cargo_env[@]+"${cargo_env[@]}"} cargo build --release --locked --bin crustcomp --manifest-path "${src_root}/Cargo.toml"
    fi

    [ -x "${STAGED_BIN}" ] || die "build succeeded but binary not found at ${STAGED_BIN}"
}

append_path_if_missing() {
    rc_file="$1"
    marker="# Added by crustcomp installer"
    export_line="export PATH=\"${BIN_DIR}:\$PATH\""

    if [ -f "${rc_file}" ] && grep -Fq "${BIN_DIR}" "${rc_file}" 2>/dev/null; then
        return 0
    fi
    touch "${rc_file}"
    printf '\n%s\n%s\n' "${marker}" "${export_line}" >> "${rc_file}"
    UPDATED_PROFILES="${UPDATED_PROFILES} ${rc_file}"
}

create_service_user() {
    if id -u "${SERVICE_USER}" >/dev/null 2>&1; then
        return 0
    fi
    nologin="$(command -v nologin || echo /bin/false)"
    if command -v useradd >/dev/null 2>&1; then
        group_opt=(--user-group)
        if getent group "${SERVICE_USER}" >/dev/null; then
            group_opt=(-g "${SERVICE_USER}")
        fi
        useradd --system "${group_opt[@]}" --no-create-home --home-dir "${SYSTEM_ROOT}" --shell "${nologin}" "${SERVICE_USER}"
    else
        getent group "${SERVICE_USER}" >/dev/null || addgroup -S "${SERVICE_USER}"
        adduser -S -D -H -h "${SYSTEM_ROOT}" -s "${nologin}" -G "${SERVICE_USER}" "${SERVICE_USER}"
    fi
    log "created system user ${SERVICE_USER}"
}

install_system() {
    create_service_user
    # Only when missing: `install -d` would reset the mode an operator chose.
    [ -d "${SYSTEM_ROOT}" ] || install -d -m 0755 -o "${SERVICE_USER}" -g "${SERVICE_USER}" "${SYSTEM_ROOT}"

    # No copy inside the root: the service user could replace it.
    cmd_bin="${BIN_DIR}/crustcomp"
    install_binary_atomic "${STAGED_BIN}" "${cmd_bin}"
    log "installed binary to ${cmd_bin}"
    "${cmd_bin}" version

    if [ "${NO_INIT}" -eq 0 ]; then
        su -s /bin/sh "${SERVICE_USER}" -c "${cmd_bin} --root ${SYSTEM_ROOT} init"
    fi
    "${cmd_bin}" --root "${SYSTEM_ROOT}" systemd generate --out /etc/systemd/system
    systemctl daemon-reload

    run_as="sudo -u ${SERVICE_USER} ${cmd_bin} --root ${SYSTEM_ROOT}"
    log "CrustComP system installation complete. Nothing was enabled or started."
    log "crustcompd does not start without an enabled Plugin. Install and enable one:"
    log "  ${run_as} marketplace add <name> <dir-or-url>"
    log "  ${run_as} plugin install <plugin>@<name>"
    log "  ${run_as} enable <plugin>"
    log "Then start the service:"
    log "  sudo systemctl enable --now crustcompd"
    log "After an upgrade, restart it instead:"
    log "  sudo systemctl restart crustcompd"
}

STAGED_BIN=""
STAGED_NOTICES=""
if should_try_release && try_install_release; then
    :
else
    build_from_source
fi

if [ "${SYSTEM}" -eq 1 ]; then
    install_system
    exit 0
fi

ROOT_BIN="${CRUSTCOMP_ROOT_DIR}/bin/crustcomp"
CMD_BIN="${BIN_DIR}/crustcomp"

install_binary_atomic "${STAGED_BIN}" "${ROOT_BIN}"
if [ "${CMD_BIN}" != "${ROOT_BIN}" ]; then
    install_binary_atomic "${STAGED_BIN}" "${CMD_BIN}"
fi

log "installed binary to ${ROOT_BIN}"
if [ "${CMD_BIN}" != "${ROOT_BIN}" ]; then
    log "installed command to ${CMD_BIN}"
fi

if [ "${NO_INIT}" -eq 0 ]; then
    "${CMD_BIN}" --root "${CRUSTCOMP_ROOT_DIR}" init
fi

UPDATED_PROFILES=""
IN_PATH=0
case ":${PATH}:" in
    *":${BIN_DIR}:"*)
        IN_PATH=1
        ;;
esac

if [ "${IN_PATH}" -eq 0 ] && [ "${NO_MODIFY_PATH}" -eq 0 ]; then
    append_path_if_missing "${HOME}/.profile"
    if [ -f "${HOME}/.bashrc" ] || [ "$(basename "${SHELL:-}")" = "bash" ]; then
        append_path_if_missing "${HOME}/.bashrc"
    fi
    if [ -f "${HOME}/.zshrc" ] || [ "$(basename "${SHELL:-}")" = "zsh" ]; then
        append_path_if_missing "${HOME}/.zshrc"
    fi
fi

log "verifying installation..."
"${CMD_BIN}" version
"${CMD_BIN}" help >/dev/null

log "CrustComP installation complete."
if [ "${IN_PATH}" -eq 0 ]; then
    if [ -n "${UPDATED_PROFILES}" ]; then
        log "Added ${BIN_DIR} to PATH in:${UPDATED_PROFILES}"
    fi
    log "Run 'export PATH=\"${BIN_DIR}:\$PATH\"' (or open a new shell), then test:"
else
    log "Run from any directory:"
fi
log "  crustcomp version"
log "  crustcomp help"

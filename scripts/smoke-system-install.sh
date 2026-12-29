#!/usr/bin/env bash
# Run `install.sh --system` from a source checkout in throwaway containers (needs Docker).
# Usage: scripts/smoke-system-install.sh <static-crustcomp-binary>
# shortcut: systemd, systemctl, cargo and the C compiler are stubs, so this checks what the installer
# does to the host, not that the unit starts; boot a VM with systemd to check that.
set -euo pipefail
bin="$(realpath "$1")"
installer="$(realpath "$(dirname "$0")/../install.sh")"

check='
    fail() { echo "FAIL: $*" >&2; exit 1; }
    mkdir -p /tmp/stubs /tmp/src
    printf "[workspace.package]\nversion = \"0.0.0\"\n" > /tmp/src/Cargo.toml
    printf "#!/bin/sh\nmkdir -p /tmp/src/target/release\ncp /mnt/crustcomp /tmp/src/target/release/\n" > /tmp/stubs/cargo
    printf "#!/bin/sh\nexit 0\n" > /tmp/stubs/cc
    printf "#!/bin/sh\necho \"\$@\" >> /tmp/systemctl.log\n" > /tmp/stubs/systemctl
    chmod 0755 /tmp/stubs/*
    export PATH="/tmp/stubs:$PATH"
    # Without HOME, as cloud-init runs it.
    install_system() { env -u HOME bash /mnt/install.sh --system --source-dir /tmp/src --no-rustup > /tmp/install.log 2>&1; }
    untouched() {
        ! id crustcomp >/dev/null 2>&1 || fail "$1: user was created"
        for path in /var/lib/crustcomp /usr/local/bin/crustcomp /etc/systemd/system/crustcompd.service; do
            [ ! -e "$path" ] || fail "$1: $path was created"
        done
    }

    ! install_system || fail "installed without systemd"
    grep -q "needs a running systemd" /tmp/install.log || { cat /tmp/install.log; fail "wrong refusal"; }
    untouched "without systemd"

    mkdir -p /run/systemd/system
    install_system || { cat /tmp/install.log; fail "install failed"; }
    cat /tmp/install.log
    [ "$(stat -c %U:%G /var/lib/crustcomp)" = crustcomp:crustcomp ] || fail "owner of the root"
    [ "$(stat -c %U:%a /usr/local/bin/crustcomp)" = root:755 ] || fail "owner or mode of the binary"
    [ ! -e /var/lib/crustcomp/bin/crustcomp ] || fail "a binary was copied into the root"
    [ "$(stat -c %U:%a /etc/systemd/system/crustcompd.service)" = root:644 ] || fail "owner or mode of the unit"
    grep -qx "User=crustcomp" /etc/systemd/system/crustcompd.service || fail "unit has no User=crustcomp"
    [ "$(cat /tmp/systemctl.log)" = daemon-reload ] || fail "systemctl: $(cat /tmp/systemctl.log)"

    echo "# kept" >> /var/lib/crustcomp/etc/global.toml
    install_system || { cat /tmp/install.log; fail "second run failed"; }
    grep -qx "# kept" /var/lib/crustcomp/etc/global.toml || fail "configuration was not kept"

    cmd="/usr/local/bin/crustcomp --root /var/lib/crustcomp disable smoke"
    su -s /bin/sh crustcomp -c "$cmd" || fail "the service user was refused"
    ! $cmd 2>/tmp/refused.log || fail "root was not refused"
    grep -q "is owned by crustcomp" /tmp/refused.log || fail "$(cat /tmp/refused.log)"

    ! bash /mnt/install.sh --root /var/lib/crustcomp --source-dir /tmp/src >/tmp/install.log 2>&1 \
        || fail "installed over the root of another user"
    grep -q -- "--system" /tmp/install.log || fail "$(cat /tmp/install.log)"
    chown root /var/lib/crustcomp
    ! install_system || fail "installed over a root owned by root"
    grep -q "chown -R crustcomp:crustcomp /var/lib/crustcomp" /tmp/install.log || fail "$(cat /tmp/install.log)"
'

# install.sh needs bash and curl. Debian 11 is past its support, so its mirrors are not relied on:
# --source-dir never calls curl, the installer only requires it to exist.
for spec in "alpine:3|apk add --no-cache -q bash curl" \
    "debian:11|ln -s /bin/false /usr/local/bin/curl" \
    "centos:7|true"; do
    image="${spec%%|*}"
    echo "== ${image}"
    docker run --rm -v "${bin}:/mnt/crustcomp:ro" -v "${installer}:/mnt/install.sh:ro" \
        "${image}" sh -ec "${spec#*|}
${check}"
done

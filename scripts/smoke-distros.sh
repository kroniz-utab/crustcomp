#!/usr/bin/env bash
# Start and stop crustcompd from one static binary on several distributions (needs Docker).
# Usage: scripts/smoke-distros.sh <crustcomp-binary>
# shortcut: containers share the host kernel, so this covers distributions, not kernel versions;
# boot VMs if a kernel-specific failure ever shows up.
set -euo pipefail
bin="$(realpath "$1")"
for image in alpine:3 debian:11 ubuntu:24.04 almalinux:8 centos:7 opensuse/leap:15; do
    echo "== ${image}"
    docker run --rm -v "${bin}:/usr/local/bin/crustcomp:ro" "${image}" sh -ec '
        export CRUSTCOMP_ROOT=/tmp/root
        mkdir /tmp/smoke
        cat > /tmp/smoke/plugin.toml <<EOF
name = "smoke"
version = "0.1.0"
entrypoint = "smoke"
crustcomp_api = "^0.1.0"
ipc_proto = "1.0"
os = "linux"
arch = "x86_64"
EOF
        printf "#!/bin/sh\nexec sleep 600\n" > /tmp/smoke/smoke
        chmod +x /tmp/smoke/smoke
        echo "smoke test, not distributed" > /tmp/smoke/LICENSE
        crustcomp version
        crustcomp init >/dev/null
        crustcomp plugin pack /tmp/smoke --bin /tmp/smoke/smoke --out /tmp/smoke.tar.zst >/dev/null
        crustcomp plugin install /tmp/smoke.tar.zst
        crustcomp enable smoke
        crustcomp start
        crustcomp status
        crustcomp status | grep -q "smoke.*running"
        crustcomp stop
    '
done

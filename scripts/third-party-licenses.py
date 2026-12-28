#!/usr/bin/env python3
"""Release license gate: bundle normal dependency licenses and supplied runtime notices.

Usage: third-party-licenses.py <cargo-metadata.json> <output> [extra notice file...]
The metadata comes from `cargo metadata --locked --filter-platform <target>`.
"""
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent

# Exact expressions that have been reviewed. Review a new one before adding it.
ALLOWED = {
    "(MIT OR Apache-2.0) AND Unicode-3.0", "Apache-2.0", "Apache-2.0 AND ISC",
    "Apache-2.0 OR BSL-1.0", "Apache-2.0 OR ISC OR MIT", "Apache-2.0 OR MIT",
    "Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT", "BSD-3-Clause",
    "BSD-3-Clause AND BSD-2-Clause", "CDLA-Permissive-2.0", "ISC", "MIT", "MIT OR Apache-2.0",
    "MIT OR Apache-2.0 OR Zlib", "MIT/Apache-2.0", "Unicode-3.0", "Unlicense OR MIT",
    "Zlib OR Apache-2.0 OR MIT",
}
# musl-COPYRIGHT comes from https://musl.libc.org/releases/musl-1.2.6.tar.gz
PREFIXES = ("LICENSE", "LICENCE", "COPYING", "COPYRIGHT", "NOTICE", "UNLICENSE")

# SDK crates published without any license file. Pinned to the reviewed versions.
SDK_WITHOUT_TEXTS = {
    "crustcomp-sdk": {
        "crust-auth": "0.2.0", "crust-config": "0.1.2", "crust-inventory": "0.1.1",
        "crust-ipc": "0.1.1", "crust-logging": "0.1.1", "crust-marketplace": "0.2.0",
        "crust-plugin-sdk": "0.1.2", "crust-recordstream": "0.1.3", "crustcomp-sdk": "0.2.0",
    },
    "seedcrust-sdk": {"crust-mseed": "0.1.2", "crust-slink-proto": "0.1.3"},
}


def texts(package):
    """(label, path) of every license text for one package."""
    crate = Path(package["manifest_path"]).parent
    files = {p for p in crate.rglob("*")
             if p.is_file() and p.name.upper().startswith(PREFIXES) and p.suffix != ".rs"}
    # Use zstd's BSD option. Keep its LICENSE and the crate's BSD notices.
    if package["name"] == "zstd-sys" and package["license"] == "BSD-3-Clause AND BSD-2-Clause":
        files.discard(crate / "zstd/COPYING")
    if package.get("license_file"):
        files.add(crate / package["license_file"])
    if files:
        return [(str(p.relative_to(crate)), p) for p in sorted(files)]
    for repo, crates in SDK_WITHOUT_TEXTS.items():
        if (crates.get(package["name"]) == package["version"]
                and package["source"] == "registry+https://github.com/rust-lang/crates.io-index"
                and package["repository"] == f"https://github.com/kroniz-utab/{repo}"):
            return [("NOTICE", HERE / "licenses" / f"{repo}-NOTICE.txt"),
                    ("LICENSE (Apache-2.0)", HERE.parent / "LICENSE")]
    return []


def main(metadata_path, output, *extra):
    metadata = json.loads(Path(metadata_path).read_text())
    packages = {p["id"]: p for p in metadata["packages"]}
    nodes = {n["id"]: n for n in metadata["resolve"]["nodes"]}
    seen, todo = set(), list(metadata["workspace_members"])
    while todo:
        node = todo.pop()
        if node not in seen:
            seen.add(node)
            # kind null is a normal dependency; dev and build dependencies are not shipped.
            todo += [d["pkg"] for d in nodes[node]["deps"]
                     if any(k["kind"] is None for k in d["dep_kinds"])]

    chunks, errors = [b"Third-party software in this crustcomp binary\n"], []

    def add(title, path):
        try:
            body = path.read_bytes()
        except OSError as error:
            errors.append(f"{title}: {error.strerror}: {path.name}")
            return
        if not body.strip():
            errors.append(f"{title}: empty file {path.name}")
        chunks.append(f"\n{'=' * 78}\n{title}\n{'=' * 78}\n".encode() + body)

    third_party = [packages[i] for i in seen - set(metadata["workspace_members"])]
    for package in sorted(third_party, key=lambda p: (p["name"], p["version"])):
        name = f"{package['name']} {package['version']}"
        if package["license"] not in ALLOWED:
            errors.append(f"{name}: license {package['license']!r} is not reviewed")
        found = texts(package)
        if not found:
            errors.append(f"{name}: no license file")
        for label, path in found:
            add(f"{name} ({package['license']}): {label}", path)
    for path in map(Path, extra):
        add(path.name, path)

    if errors:
        sys.exit("\n".join(["third-party-licenses: failed", *errors]))
    Path(output).write_bytes(b"".join(chunks))
    print(f"third-party-licenses: {len(third_party)} crates")


if __name__ == "__main__":
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    main(*sys.argv[1:])

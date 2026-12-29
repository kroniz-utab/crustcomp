# Provenance

Where the contents of this repository and of the `crustcomp` binary come from. Licence texts for linked software are in `THIRD-PARTY-LICENSES.txt` inside each release archive; see also [NOTICE](NOTICE).

AI tools were used to write this project. Upstream source, including SeisComP source (AGPL-3.0), was read during development. This is not a clean-room implementation. See [ADR-0005](docs/adr/0005-apache2-clean-room-linux-x86_64.md).

Relationship is one of: **own work**, **adapted** (includes copied or translated), **interface facts only** (names, formats, layouts), **reference read** (the source was read while the code was written).

## This repository

| Area | Source and version | Source licence | Relationship | Status |
| :--- | :--- | :--- | :--- | :--- |
| `bins/crustcomp`: Supervisor and CLI | SeisComP `seiscomp` 7.5.0 and 6.9.2 (control script and kernel), cited in [research notes](docs/research/) | AGPL-3.0 | reference read | No adaptation recorded |
| `bins/crustcomp/src/cmd_import.rs`: `import seiscomp` command | SeisComP configuration and directory layout; the parser is in `crust-config`, below | AGPL-3.0 | interface facts only | No adaptation recorded in this file |
| `bins/crustcomp/tests/cli_import_seiscomp.rs`: import fixtures | SeisComP file layout | n/a | interface facts only | Replaced with synthetic data in [#83](https://github.com/kroniz-utab/crustcomp/pull/83); earlier fixtures remain in git history |
| Other test fixtures under `bins/crustcomp/tests` | StationXML and SC3ML element names and namespaces; names of real stations | n/a | interface facts only | Compared with SeisComP 7.5.0 on 2026-12-28: station coordinates that also appear in its documentation were replaced with invented ones |
| `install.sh`, `scripts/`, `.github/` | this project | Apache-2.0 | own work | No third-party source recorded |
| `docs/guides`, `docs/agent-pack`, `docs/adr` | this project | Apache-2.0 | own work | SeisComP is named where migration is described |
| `docs/research` | SeisComP documentation and source; Rust and Linux documentation | AGPL-3.0 and others | reference read | Historical research notes |
| `CODE_OF_CONDUCT.md` | Contributor Covenant 2.1 | CC BY 4.0 | adapted | Attributed in the file |
| `scripts/licenses/musl-COPYRIGHT` | musl 1.2.6 | MIT | copied | Shipped in the release licence texts |

## Linked into the binary

Versions are those in `Cargo.lock`. Details are in each SDK's own `PROVENANCE.md`.

| Area | Source and version | Source licence | Relationship | Status |
| :--- | :--- | :--- | :--- | :--- |
| `crust-config`: SeisComP importer | SeisComP public configuration documentation | n/a | interface facts only | The `.cfg` parser in the locked `crust-config` 0.1.3 was rewritten from a specification by an implementer who did not see the earlier code. SeisComP source had been read for the earlier code |
| `crust-inventory`, `crust-plugin-sdk`, `crust-auth`, `crust-ipc`, `crust-marketplace`, `crust-logging` | [crustcomp-sdk](https://github.com/kroniz-utab/crustcomp-sdk/blob/development/PROVENANCE.md) | see there | see there | see there |
| `crust-recordstream` | EarthScope libslink 4.4.0 | Apache-2.0 | adapted (parts) | Attributed in the release licence texts |
| `crust-slink-proto` | EarthScope libslink 4.4.0 | Apache-2.0; glob matcher public domain | adapted (parts) | Attributed in the release licence texts |
| `crust-mseed` | EarthScope libmseed 3.1.11, with code from the y2038 project and Amazon aws-checksums | Apache-2.0 and MIT | adapted | Attributed in the release licence texts. The planned day-of-year rewrite is in the locked 0.1.4: see [seedcrust-sdk](https://github.com/kroniz-utab/seedcrust-sdk/blob/development/PROVENANCE.md) |
| Other crates | crates.io, per `Cargo.lock` | permissive | unmodified dependencies | Checked and bundled by `scripts/third-party-licenses.py` |

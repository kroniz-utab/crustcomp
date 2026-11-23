# CrustComP Core Implementation Map

**Goal:** Build the agnostic, Apache-2.0 **CrustComP** core platform (`crustcomp` CLI, `crustcompd` Supervisor, `crust-config`, `crust-inventory`, `crust-ipc`, `crust-plugin-sdk`) natively for Linux `x86_64`, enabling independent Plugin repositories (`seedcrust`, `crustarc`, `crust-watcher`, etc.) to be installed and run seamlessly.

Reference oracle (kept untouched): `/home/utabdev/seis-project/seiscomp`

## Index

- Domain Glossary: [GLOSSARY.md](file:///home/utabdev/seis-project/crustcomp/GLOSSARY.md)
- Accepted ADRs: `docs/adr/0001` through `docs/adr/0009`
- Core Roadmap: [PLAN.md](file:///home/utabdev/seis-project/crustcomp/docs/PLAN.md)
- Parked SeedCrust Notes: [SEEDCRUST_NOTES.md](file:///home/utabdev/seis-project/crustcomp/docs/SEEDCRUST_NOTES.md)
- Research Notes:
  - [seiscomp-architecture.md](file:///home/utabdev/seis-project/crustcomp/docs/research/seiscomp-architecture.md)
  - [seedlink-protocol-and-mseed.md](file:///home/utabdev/seis-project/crustcomp/docs/research/seedlink-protocol-and-mseed.md)
  - [modular-plugin-ipc.md](file:///home/utabdev/seis-project/crustcomp/docs/research/modular-plugin-ipc.md)

## Core Waves & Unit Claim Table

| Wave | Unit / Crate | Scope | Status | Notes |
| ---: | :--- | :--- | :--- | :--- |
| C1 | `crates/crust-config` | `$CRUSTCOMP_ROOT` (`~/.crustcomp`), 6-step TOML precedence, Station Bindings/Profiles, generic `tags`, `import seiscomp` | `done` | `crust-config` + `crustcomp init` / `config show` implemented (`cargo test`: 7 passed); `import seiscomp` tracked in #3 |
| C2 | `crates/crust-inventory` | Native StationXML / SC3ML / Dataless SEED parsing, pluggable `files`/`orchestrator`/`sql` source, atomic `inventory.rkyv` `mmap` cache | `open` | Depends on C1 |
| C3 | `crates/crust-ipc` + `crates/crust-plugin-sdk` | Versioned UDS/SHM/TLS IPC primitives, `plugin.toml` manifest schema, live `reload`/`assign-stations` RPC, `Scope` filter hook | `open` | Depends on C1, C2 |
| C4 | `bins/crustcomp` | CLI (`init`, `marketplace add/list/update/remove`, `plugin search/install/list/upgrade/remove/new`, `inventory sync`, `import seiscomp`), pre-install compatibility gate, `crustcompd` Supervisor, `systemd generate` | `open` | Depends on C1–C3 |
| C5 | Core Integration Gate & Agent Pack | Dummy Plugin end-to-end tests, binary size & RSS benchmarks, bundled AI agent skill/MCP pack for scaffolding standard Plugins | `open` | Core completion checkpoint |

## Explicitly Out of Scope for This Repository

- Individual Plugins (`seedcrust`, `crustarc`, `crust-watcher`, `crust-bus`, `crust-coord`, `crust-scope`, processing Plugins) — each lives in its own repository per `ADR-0008`.
- Desktop Qt GUIs (`scconfig`, `scolv`, `scrttv`).
- Modifying `/home/utabdev/seis-project/seiscomp`.

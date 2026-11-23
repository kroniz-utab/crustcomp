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
| C1 | `crates/crust-config` | `$CRUSTCOMP_ROOT` (`~/.crustcomp`), 6-step TOML precedence, Station Bindings/Profiles, generic `tags`, `import seiscomp` | `done` | `crust-config`, `init`/`config show` (#2), and `import seiscomp` (#3) complete |
| C2 | `crates/crust-inventory` | Native StationXML / SC3ML / Dataless SEED parsing, pluggable `files`/`orchestrator`/`sql` source, atomic `inventory.rkyv` `mmap` cache | `done` | `crust-inventory` + `inventory sync`/`list` (#4) complete |
| C3 | `crates/crust-ipc` + `crates/crust-plugin-sdk` | Versioned UDS/SHM/TLS IPC primitives, `plugin.toml` manifest schema, live `reload`/`assign-stations` RPC, `Scope` filter hook | `done` | Core IPC (`UDS`/`shm://`/`TLS`), `PluginContext`/`PluginRuntime` (#6), and live `reload`/fenced `assign-stations`/`unassign-stations`/`Scope` (#7) complete |
| C4 | `bins/crustcomp` | CLI (`init`, `marketplace`, `plugin`, `inventory sync`, `import seiscomp`), pre-install compatibility gate, `crustcompd` Supervisor, `systemd generate` | `done` | `crust-marketplace`, `crustcompd` Supervisor, `plugin new`/`pack`, `systemd generate`, and `agent-pack`/`mcp` (#5, #6, #8) complete |
| C5 | Core Integration Gate & Agent Pack | Dummy Plugin end-to-end tests, binary size & RSS benchmarks, bundled AI agent skill/MCP pack for scaffolding standard Plugins | `done` | 44 workspace tests pass (`cargo fmt`, `clippy -D warnings`); `target/release/crustcomp` = 5,455,376 B; debug idle `crustcompd` `VmRSS` = 9,596 KiB |

## Explicitly Out of Scope for This Repository

- Individual Plugins (`seedcrust`, `crustarc`, `crust-watcher`, `crust-bus`, `crust-coord`, `crust-scope`, processing Plugins) — each lives in its own repository per `ADR-0008`.
- Desktop Qt GUIs (`scconfig`, `scolv`, `scrttv`).
- Modifying `/home/utabdev/seis-project/seiscomp`.

# CrustComP Core Implementation Map

**Goal:** Build the agnostic, Apache-2.0 **CrustComP** core platform (`crustcomp` CLI, `crustcompd` Supervisor, `crust-config`, `crust-inventory`, `crust-ipc`, `crust-plugin-sdk`) natively for Linux `x86_64`, enabling independent Plugin repositories (`seedcrust`, `crustarc`, `crust-watcher`, etc.) to be installed and run seamlessly.

Reference oracle (kept untouched): `/home/utabdev/seis-project/seiscomp`

## Index

- Domain Glossary: [GLOSSARY.md](file:///home/utabdev/seis-project/crustcomp/GLOSSARY.md)
- Accepted ADRs: `docs/adr/0001` through `docs/adr/0011`
- Core Roadmap: [PLAN.md](file:///home/utabdev/seis-project/crustcomp/docs/PLAN.md)
- SeedCrust Handoff (external repo): [seedcrust/HANDOFF.md](file:///home/utabdev/seis-project/seedcrust/HANDOFF.md)
- Research Notes:
  - [seiscomp-architecture.md](file:///home/utabdev/seis-project/crustcomp/docs/research/seiscomp-architecture.md)
  - [modular-plugin-ipc.md](file:///home/utabdev/seis-project/crustcomp/docs/research/modular-plugin-ipc.md)

## Core Waves & Unit Claim Table

| Wave | Unit / Crate | Scope | Status | Notes |
| ---: | :--- | :--- | :--- | :--- |
| C1 | `crates/crust-config` | `$CRUSTCOMP_ROOT` (`~/.crustcomp`), 6-step TOML precedence, Station Bindings/Profiles, generic `tags`, `import seiscomp` | `done` | `crust-config`, `init`/`config show` (#2), and `import seiscomp` (#3) complete |
| C2 | `crates/crust-inventory` | Native StationXML / SC3ML / Dataless SEED parsing, pluggable `files`/`orchestrator`/`sql` source, atomic `inventory.rkyv` & opt-in `inventory-responses.rkyv` `mmap` caches | `done` | `crust-inventory` + `inventory sync`/`list` (#4) plus Tier 2 `MmapResponseInventory`/`DirectResponseInventory` & `RestrictedStatus` (#22/#25) complete |
| C3 | `crates/crust-ipc` + `crates/crust-plugin-sdk` | Versioned UDS/SHM/TLS IPC primitives, `plugin.toml` manifest schema, live `reload`/`assign-stations` RPC, `Scope` filter hook, `open_response_inventory()`, `"event-store"` contract (`TOPIC_EVENT = 4`) | `done` | Core IPC (`UDS`/`shm://`/`TLS`), `PluginContext`/`PluginRuntime` (#6), live `reload`/fenced `assign-stations`/`unassign-stations`/`Scope` (#7), `crustcomp_sdk::plugin::event` (#22/#26), and `open_response_inventory()` (#22/#27) complete |
| C4 | `bins/crustcomp` | CLI (`init`, `marketplace`, `plugin`, `inventory sync/list [--with-responses]`, `import seiscomp`), pre-install compatibility gate, `crustcompd` Supervisor, `systemd generate` | `done` | `crust-marketplace`, `crustcompd` Supervisor, `plugin new`/`pack`, `systemd generate`, `agent-pack`/`mcp` (#5, #6, #8), and `--with-responses` / contract sync (#22/#27) complete |
| C5 | Core Integration Gate & Agent Pack | Dummy Plugin end-to-end tests, binary size & RSS benchmarks, bundled AI agent skill/MCP pack for scaffolding standard Plugins | `done` | 288 workspace tests pass across 20 test binaries (`cargo fmt`, `clippy -D warnings`) plus strict `CRUSTCOMP_REQUIRE_SEEDCRUST=1` (`20/20`); `target/release/crustcomp` = 6,625,112 B; debug idle `crustcompd` `VmRSS` = 10,040 KiB |

## Explicitly Out of Scope for This Repository

- Individual Plugins (`seedcrust`, `crustarc`, `crust-watcher`, `crust-bus`, `crust-coord`, `crust-scope`, processing Plugins) — each lives in its own repository per `ADR-0008`.
- Desktop Qt GUIs (`scconfig`, `scolv`, `scrttv`).
- Modifying `/home/utabdev/seis-project/seiscomp`.

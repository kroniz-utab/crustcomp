# CrustComP Core Architecture & Implementation Plan

## 1. Vision & Scope of This Repository

**CrustComP** is an Apache-2.0 licensed, ultra-lightweight modular seismological platform written in Rust for Linux `x86_64` (see [ADR-0001](adr/0001-out-of-process-static-plugins.md) through [ADR-0011](adr/0011-canonical-event-store-ipc-contract.md)). It was not developed clean-room; see [ADR-0005](adr/0005-apache2-clean-room-linux-x86_64.md) for source inspection and provenance.

Per **ADR-0009**, **this repository (`kroniz-utab/crustcomp`) contains strictly the agnostic CrustComP core platform and Plugin SDK**. Functional Plugins (`seedcrust`, `crustarc`, `crust-watcher`, `crust-bus`, `crust-coord`, `crust-scope`, processing Plugins) are published through **Marketplaces** (single-plugin or multi-plugin repositories with `marketplace.toml`) and selectively installed into `$CRUSTCOMP_ROOT/plugins/<name>/` via `crustcomp marketplace add` and `crustcomp plugin install <plugin>@<marketplace>`.

---

## 2. Core Cargo Workspace Layout (`crustcomp/`)

```text
crustcomp/
├── Cargo.toml                       # Workspace manifest (Apache-2.0, Linux x86_64)
├── AGENTS.md / CLAUDE.md            # Engineering agent instructions
├── GLOSSARY.md                      # Canonical CrustComP domain vocabulary
├── docs/
│   ├── PLAN.md                      # This core roadmap
│   ├── adr/                         # Accepted Architectural Decision Records (0001-0011)
│   ├── agents/                      # Issue tracker, triage labels, domain doc rules
│   └── research/                    # Primary-source SeisComP, SeedLink, & IPC notes
├── rust/                            # rust-anything tracking artifacts (MAP.md, DECISIONS.md)
├── crates/
│   ├── crust-config/                # Layered TOML config, Station Bindings, Binding Profiles, SeisComP importer
│   ├── crust-inventory/             # Native StationXML / SC3ML / Dataless SEED reader + pluggable source + `inventory.rkyv` & opt-in `inventory-responses.rkyv` caches
│   ├── crust-ipc/                   # Dual-plane IPC (UDS, mmap shm:// ring contract, TLS framing, versioned handshake)
│   └── crust-plugin-sdk/            # plugin.toml schema, live reload/assign-stations RPC, Scope hook, `open_response_inventory()`, `"event-store"` IPC (`TOPIC_EVENT`)
└── bins/
    └── crustcomp/                   # Core CLI, plugin installer/compat gate, template scaffolder, & crustcompd Supervisor
```

---

## 3. `$CRUSTCOMP_ROOT` Runtime Layout (Default: `~/.crustcomp`)

```text
~/.crustcomp/                        # Overridable via CRUSTCOMP_ROOT
├── bin/crustcomp                    # Core CLI + crustcompd Supervisor
├── plugins/<name>/                  # Installed Plugin binary, plugin.toml, defaults.toml
├── etc/
│   ├── global.toml                  # Node identity, inventory.source/read_mode, logging, remote peers
│   ├── plugins/<name>.toml          # User overrides per Plugin (preserved across upgrades)
│   ├── inventory/                   # Native StationXML, SC3ML, and Dataless SEED files
│   └── bindings/
│       ├── profiles/<name>.toml     # Reusable Binding Profiles
│       └── stations/<NET>_<STA>.toml# Per-station Station Bindings (including generic tags)
└── var/
    ├── run/                         # UDS sockets, SHM handles, supervisor PID/state
    ├── data/                        # Plugin data dirs, optional SQLite DB
    ├── cache/                       # Compiled read-only mmap caches (`inventory.rkyv`, opt-in `inventory-responses.rkyv`)
    └── log/                         # Structured logs
```

---

## 4. Phased Implementation Roadmap (CrustComP Core)

All development happens on the `development` branch, promoting to `nightly` (beta) and `stable` (release).

### Wave C1 — Workspace & `crates/crust-config`
- Scaffold Cargo workspace (`Apache-2.0`, strict `clippy -D warnings`, `rustfmt`).
- Implement `$CRUSTCOMP_ROOT` path resolver (default `~/.crustcomp`, `CRUSTCOMP_ROOT` env override).
- Implement 6-step TOML config loader (`plugins/<name>/defaults.toml` -> `etc/global.toml` -> `etc/plugins/<name>.toml` -> `Binding Profile` -> `Station Binding` -> CLI overrides) with generic station `tags`.
- Implement `crustcomp import seiscomp <$SEISCOMP_ROOT>` converter for legacy `.cfg` and `etc/key/` files.

### Wave C2 — `crates/crust-inventory`
- Implement native readers for **FDSN StationXML**, **SeisComP SC3ML**, and **Dataless SEED** dropped into `etc/inventory/`.
- Implement `InventoryReader` / `ResponseInventoryReader` and the SQL query adapter (`SqlInventoryQuery`) (`source = "files" | "orchestrator" | "sqlite" | "postgres"`, `read_mode = "rkyv" | "sql"`).
- Implement atomic `inventory.rkyv` compiler (`inventory.rkyv.tmp` -> `rename()`) and zero-copy `MAP_SHARED | PROT_READ` `mmap` reader (`MmapInventory`) so all local Plugins share one physical RAM image, plus opt-in Tier 2 `var/cache/inventory-responses.rkyv` (`MmapResponseInventory`, `DirectResponseInventory`) for full instrument-response cascades and `restrictedStatus`.

### Wave C3 — `crates/crust-ipc` & `crates/crust-plugin-sdk`
- Implement versioned IPC handshake (`proto_major.proto_minor`), Unix Domain Socket transport (`var/run/<plugin>.sock`), and zero-copy `mmap` shared-memory ringbuffer contract (`shm://`) with transparent remote TLS framing.
- Implement `plugin.toml` manifest schema (compatibility matrix: `crustcomp_api`, `ipc_proto`, `os`/`arch`, dependencies, provided/consumed capabilities including `CAPABILITY_EVENT_STORE = "event-store"`).
- Implement the standard Plugin runtime harness in `crust-plugin-sdk`: live control-socket RPC (`health`, `status`, `reload`, `assign-stations`, `unassign-stations` with fencing generation), optional `Scope` filter hook, `PluginContext::open_response_inventory()`, canonical `crust_plugin_sdk::event` (`TOPIC_EVENT = 4`) IPC helpers, and structured JSON logging.

### Wave C4 — `bins/crustcomp` (CLI, Marketplace & Plugin Manager, Templates & `crustcompd` Supervisor)
- `crustcomp init` — bootstraps `~/.crustcomp` layout and default `etc/global.toml`.
- `crustcomp marketplace add | list | update | remove` — registers and syncs Marketplace catalogs (`marketplace.toml` from Git repos, HTTP indexes, or local directories; each Marketplace can publish one or many Plugins and Bundles).
- `crustcomp plugin search | install | list | upgrade | remove` — selectively installs individual Plugins (`seedcrust@official`) or Bundles (`--bundle acquisition@official`) as `.tar.zst` archives with SHA-256/Ed25519 verification, local offline tarball support, and strict pre-install compatibility gating (`--force` for dev only).
- `crustcomp plugin new <name>` — scaffolds a ready-to-build standalone Plugin or multi-plugin Marketplace repository (`marketplace.toml`, `Cargo.toml`, `plugin.toml`, `defaults.toml`, `crust-plugin-sdk` entrypoint, healthcheck, test harness).
- `crustcompd` Supervisor — dependency-ordered startup, crash restart with exponential backoff, `start / stop / restart / reload / status / logs`, and `crustcomp systemd generate`.
- `crustcomp inventory sync [--with-responses]` & `list [--with-responses]` — validates `etc/inventory/` and atomically rebuilds `var/cache/inventory.rkyv` (plus opt-in `var/cache/inventory-responses.rkyv` when `--with-responses` or `[inventory].sync_responses = true`), notifying running Plugins to remap.

### Wave C5 — Verification, Benchmark & AI Agent Plugin Pack
- End-to-end integration tests with a reference dummy Plugin verifying install gate, supervisor lifecycle, hot reload, live station assignment, UDS/SHM IPC, and `inventory.rkyv` zero-copy sharing.
- Measure `crustcomp` binary size (target ~4–6 MB stripped) and idle supervisor RSS (target ~2–4 MB).
- Bundle standard MCP / Agent Skill documentation inside CrustComP so AI agents can scaffold and validate new standard Plugins.

---

## 5. Subsequent Separate Plugin Repositories (After Core Complete)

1. **`seedcrust`** — SeedLink v3.1 & v4.0 acquisition server (moved to [seedcrust/HANDOFF.md](https://github.com/kroniz-utab/seedcrust/blob/HEAD/HANDOFF.md)).
2. **`crustarc`** — SDS/BUD waveform archiver (replaces `slarchive`).
3. **`crust-watcher`** — Real-time latency & QC monitor (replaces `slmon`).
4. **`crust-bus`** — Optional pub-sub messaging broker & SQLite/Postgres event store (replaces `scmaster`).
5. **`crust-coord`** — Optional cluster-agnostic Orchestrator Plugin (`k3s` / bare-metal Raft Drivers for 2,000+ station load balancing & failover).
6. **`crust-scope`** — Optional regionalization & visibility-scoping Plugin.
7. **Processing Plugins** — `crust-pick`, `crust-loc`, `crust-amp`, `crust-mag`, `crust-event`, `crust-fdsnws`.

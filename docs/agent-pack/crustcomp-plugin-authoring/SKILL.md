---
name: crustcomp-plugin-authoring
description: Author, package, and verify out-of-process CrustComP Plugins and Marketplaces against the Core SDK and IPC contract.
---

# CrustComP Plugin Authoring Contract

Use this guide when building or validating an out-of-process CrustComP **Plugin** or **Marketplace** repository (ADR-0001 through ADR-0011).

**The Plugin contract:** a valid `plugin.toml`, matching API and IPC versions, and an answer to `Health` on the control socket (`var/run/<plugin>.sock`). `crustcomp-sdk` is the official way to meet it; any language may be used. A wrong manifest or version is refused at install. A Plugin that never answers `Health` keeps running, but after 30 s `crustcomp status` reports it (`contract=unmet`, `contract_unmet` in `--json`) and its log gets one warning per start. A Plugin that opens its control socket but never replies is treated as hung and restarted. The contract covers compatibility, not safety: a Plugin that meets it can still do harm.

## 1. Quick Scaffolding

Generate a ready-to-build Plugin or Marketplace skeleton directly with `crustcomp`:

```bash
# Single-Plugin repository
crustcomp plugin new my-plugin [--out <dir>] [--sdk-path <path-to-crustcomp-sdk>]

# Multi-Plugin Marketplace repository (includes marketplace.toml, [bundles], workspace Cargo.toml)
crustcomp plugin new my-plugin --marketplace [--out <dir>] [--sdk-path <path-to-crustcomp-sdk>]

# Package compiled Plugin into a .tar.zst archive
crustcomp plugin pack <plugin_dir> [--bin <path-to-binary>] [--out <file.tar.zst>] \
    [--license <file>] [--notice <file>] [--third-party-licenses <file>]
```

## 2. Manifest Schemas

### `plugin.toml`

Every Plugin archive (`<name>-<version>.tar.zst`) contains `plugin.toml`, optional `defaults.toml`, the executable binary at `entrypoint`, and the licence files:

| File | Packed from | Rule |
| :--- | :--- | :--- |
| `LICENSE` | `<plugin_dir>/LICENSE` or `--license` | Required. `plugin new` writes the Apache-2.0 text. |
| `NOTICE` | `<plugin_dir>/NOTICE` or `--notice` | When the project has one. |
| `THIRD-PARTY-LICENSES.txt` | `<plugin_dir>/THIRD-PARTY-LICENSES.txt` or `--third-party-licenses` | Texts of everything linked into the binary. Without it `plugin pack` warns. |

An empty licence file is an error. The manifest:

```toml
name = "my-plugin"
version = "0.1.0"
description = "Short description of the Plugin"
entrypoint = "my-plugin"
crustcomp_api = "^0.1.0"
ipc_proto = "1.0"
os = "linux"
arch = "x86_64"
dependencies = []
provides = []       # e.g. ["event-store"] for event/catalog providers
consumes = []       # e.g. ["event-store"] for event/catalog consumers
```

`version` must be SemVer (such as `0.1.4` or `0.1.4-nightly.2`), or `plugin pack` refuses it.

Pre-install compatibility gate enforced by `crustcomp plugin install`:
- `os` must match `"linux"`, `arch` must match `"x86_64"` (ADR-0005).
- `crustcomp_api` is a `semver` requirement matched against Core API version `0.1.0`.
- `ipc_proto` (`"<major>.<minor>"`) major version must match `IPC_PROTO_MAJOR` (`1`).
- Every entry in `dependencies` must already be installed or in the same Bundle transaction.
- Canonical event/catalog capability token: `CAPABILITY_EVENT_STORE` (`"event-store"`).

`--force` skips only these compatibility checks (and overwrites an existing install); it never skips a Marketplace's SHA-256, signature or catalog-to-manifest checks. Also enforced for Marketplace installs: a lower or incomparable `version` than the installed one needs `--allow-downgrade`, so publish SemVer versions; and unencrypted (`http://`, `git://`, `ftp://`) non-loopback URLs need a signed Marketplace and `--allow-insecure`. An unsigned Marketplace (no `public_key`) draws a warning.

### `marketplace.toml`

A Marketplace directory, Git repo, or HTTP index publishes `marketplace.toml`:

```toml
[marketplace]
name = "official"
description = "Curated CrustComP Plugins"
# Optional 64-hex Ed25519 verifying key. Pinned by `crustcomp marketplace add`; a later
# `marketplace update` whose catalog changes or drops it is rejected (to rotate keys,
# users run `crustcomp marketplace remove` + `add`):
# public_key = "..."

[[plugins]]
name = "my-plugin"
version = "0.1.0"
description = "Short description"
archive = "dist/my-plugin-0.1.0.tar.zst"
sha256 = "<64-hex-sha256>"
# signature = "<128-hex-ed25519-signature>"
crustcomp_api = "^0.1.0"
ipc_proto = "1.0"
os = "linux"
arch = "x86_64"
dependencies = []

[bundles]
default = ["my-plugin"]
```

### How users install it

`crustcomp init` registers the [official catalog](https://github.com/kroniz-utab/crustcomp-plugins) as `official`, so users run `crustcomp plugin search` and `crustcomp plugin install <plugin>` (or `--bundle <bundle>`). To list a Plugin there, follow its [CONTRIBUTING.md](https://github.com/kroniz-utab/crustcomp-plugins/blob/main/CONTRIBUTING.md). Your own catalog needs `crustcomp marketplace add <name> <url>` first.

## 3. `crustcomp_sdk::plugin` Runtime Contract

All production Rust code MUST forbid panics in non-test builds:

```rust
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
```

Generated plugins depend on the facade crate `crustcomp-sdk = "0.3.0"` from crates.io.

Key SDK primitives (`crustcomp_sdk::plugin`):

- **`PluginContext`**:
  - `PluginContext::load(plugin_name)` / `PluginContext::load_with_root(root, plugin_name)` resolves `$CRUSTCOMP_ROOT` (`load_with_root` path, else `CRUSTCOMP_ROOT`, else an existing `~/.crustcomp`, else an existing `/var/lib/crustcomp`, else `~/.crustcomp`), merges the 6-layer TOML config (`plugins/<name>/defaults.toml` -> `etc/global.toml` -> `etc/plugins/<name>.toml` -> `Binding Profile`s -> `Station Binding` -> CLI `--set`), and maps `var/cache/inventory.rkyv` read-only via `MmapInventory` if present.
  - `ctx.config()` returns the resolved `ResolvedConfig` (`as_value()`, `deserialize::<T>()`, `tags()`).
  - `ctx.inventory()` returns `Option<&MmapInventory>` for lightweight station/channel metadata (`var/cache/inventory.rkyv`).
  - `ctx.open_response_inventory()` returns `Result<Option<MmapResponseInventory>, PluginSdkError>` to open the opt-in Tier 2 response cache (`var/cache/inventory-responses.rkyv`, schema v1) on demand for full instrument-response cascades and `restrictedStatus` (`Ok(None)` when absent). Populate it with `crustcomp inventory sync --with-responses` or `[inventory].sync_responses = true` in `etc/global.toml`, and inspect it with `crustcomp inventory list --with-responses`.
  - `ctx.cached_station_tags(network, station)` and `ctx.station_tags(&StationId)` expose generic station `tags`.
  - `ctx.reload()` re-resolves config layers and atomically remaps `inventory.rkyv`; subsequent `ctx.open_response_inventory()` calls read the latest `inventory-responses.rkyv`.
- **`PluginHooks`**:
  - `on_reload(&mut self, ctx: &PluginContext) -> Result<(), String>`
  - `on_assign_stations(&mut self, generation: u64, stations: &[String]) -> Result<(), String>`
  - `on_unassign_stations(&mut self, generation: u64, stations: &[String]) -> Result<(), String>`
  - `on_scope_filter(&mut self, rules: &[String]) -> Result<(), String>`
  - `allows_station(&self, rules: &[String], network: &str, station: &str, tags: &[String]) -> bool`
  - `on_shutdown(&mut self)`
- **`PluginRuntime`**:
  - `PluginRuntime::with_hooks(ctx, Box::new(hooks))` binds `$CRUSTCOMP_ROOT/var/run/<plugin>.sock` and services `ControlRequest` RPCs (`Ping`, `Health`, `Status`, `InventoryStats`, `Reload`, `AssignStations`, `UnassignStations`, `SetScope`, `VisibleStations`, `Shutdown`) plus `SIGTERM`/`SIGINT`.
  - `crustcompd` probes `Health` every 250 ms with a 500 ms timeout. A plugin whose bound control socket fails every probe for 30 s is sent `SIGTERM` (then `SIGKILL` after its stop grace) and restarted with backoff, so never block the control loop on long work.
  - `runtime.shutdown_handle()` returns a cloneable, `Send + Sync` `PluginShutdownHandle` (`request_shutdown()`, `is_shutdown()`) so multi-threaded daemons can stop `PluginRuntime::run()` cleanly when a worker thread exits.
  - `runtime.with_event_handler(Box::new(handler))` / `runtime.set_event_handler(...)` handles single-frame `TOPIC_EVENT = 4` `EventStoreHandler` RPCs on `var/run/<plugin>.sock` alongside control RPCs (use `serve_event_connection` for streaming `Subscribe` connections).
  - Fencing: `AssignStations`/`UnassignStations` generations start at 1 and must strictly increase (the initial generation is 0, so `generation: 0` is rejected as `stale_generation`).
  - Control connections get a 150 ms wall-clock budget for handshake plus first request frame; slower or silent clients are dropped. Event responses/notifications above 16 MiB are answered with `EventErrorCode::LimitExceeded` instead of killing the connection.
  - `runtime.visible_stations()` intersects `Inventory` with active `assigned_stations` and active `Scope` rules. Once an assignment has been applied, an empty assignment drains all stations; with no assignment ever applied (standalone mode) every inventory station is visible.
- **`ScopeFilter` / `ScopeProvider`**:
  - Built-in generic rules: `tag:<tag>`, `net:<NET>`, `station:<NET.STA>`, and `<NET.STA>` wildcards (`*`, `?`).
  - Replaceable via `runtime.with_scope_provider(...)` or `runtime.set_scope_provider(...)`.
- **`log_structured(level, plugin, msg)`**:
  - Emits structured JSON lines to stdout, captured by `crustcompd` into `var/log/<plugin>.log`.
- **Canonical Event/Catalog Contract (`crustcomp_sdk::plugin::event`)**:
  - Capability token: `CAPABILITY_EVENT_STORE = "event-store"`; discovery via `discover_event_store_providers(&root)`.
  - Data model: `EventRecord`, `OriginRecord`, `MagnitudeRecord`, `ArrivalRecord`.
  - Query & pub/sub envelopes over `TOPIC_EVENT = 4`: `EventQuery` (0-based `offset`, `EventGeoFilter`, `EventOrderBy`, `validate()`), `EventSubscriptionFilter`, `EventStoreRequest`, `EventStoreResponse`, `EventBusNotification`, `EventIpcError`.
  - Server/client helpers: `EventStoreHandler` trait, `handle_event_connection` / `serve_event_connection` / `dispatch_event_request`, `send_event_request`, `send_event_request_uds`, `send_event_response`, `send_event_error`, `send_event_notification`, `recv_event_notification`.

## 4. IPC Protocol & Versioning (`crustcomp_sdk::ipc`)

- Wire magic: `IPC_MAGIC = b"CRST"`.
- Protocol version constants: `IPC_PROTO_MAJOR = 1`, `IPC_PROTO_MINOR = 0`.
  - Major version mismatch fails fast (`IpcError::IncompatibleProtocol`).
  - Minor version differences within the same major version are backward compatible.
- Topic constants: `TOPIC_CONTROL_REQ = 1`, `TOPIC_CONTROL_RESP = 2`, `TOPIC_WAVEFORM = 3`, `TOPIC_EVENT = 4`, `TOPIC_HEARTBEAT = 5` (JSON RPCs/notifications use `FLAG_JSON` and `FLAG_ERROR`).
- Transports:
  - Control & event/catalog RPCs/pub-sub: Unix Domain Sockets (`var/run/<plugin>.sock`, `connect_uds` / `accept_uds`).
  - High-throughput waveforms: lock-free `mmap` ringbuffer (`shm://<path>`, `ShmRingWriter` / `ShmRingReader`). When the writer restarts and recreates the ring, a reader first drains the old ring, then reattaches and returns `OverrunGap { missed: 0 }`; reconcile by payload sequence (for example, backfill) as for any other gap.
  - Remote peers: TLS framing (`connect_tls` / `accept_tls`) sharing `FrameConn`.

## 5. Verification Checklist

Before releasing or installing a Plugin:

1. Format & lint cleanly with zero warnings:
   ```bash
   cargo fmt --check
   cargo clippy --all-targets -- -D warnings
   cargo test
   ```
2. Package and verify installation compatibility gate:
   ```bash
   cargo build --release
   crustcomp plugin pack <plugin_dir> --out <plugin>-0.1.0.tar.zst
   crustcomp --root /tmp/crust-verify init
   crustcomp --root /tmp/crust-verify plugin install ./<plugin>-0.1.0.tar.zst
   ```
3. Verify `crustcompd` Supervisor lifecycle:
   ```bash
   crustcomp --root /tmp/crust-verify enable <plugin>
   crustcomp --root /tmp/crust-verify start
   crustcomp --root /tmp/crust-verify status --json
   crustcomp --root /tmp/crust-verify reload --json
   crustcomp --root /tmp/crust-verify stop
   ```

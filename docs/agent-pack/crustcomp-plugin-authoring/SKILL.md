---
name: crustcomp-plugin-authoring
description: Author, package, and verify out-of-process CrustComP Plugins and Marketplaces against the Core SDK and IPC contract.
---

# CrustComP Plugin Authoring Contract

Use this guide when building or validating an out-of-process CrustComP **Plugin** or **Marketplace** repository (ADR-0001 through ADR-0009).

## 1. Quick Scaffolding

Generate a ready-to-build Plugin or Marketplace skeleton directly with `crustcomp`:

```bash
# Single-Plugin repository
crustcomp plugin new my-plugin [--out <dir>] [--sdk-path <path-to-crust-plugin-sdk>]

# Multi-Plugin Marketplace repository (includes marketplace.toml, [bundles], workspace Cargo.toml)
crustcomp plugin new my-plugin --marketplace [--out <dir>] [--sdk-path <path-to-crust-plugin-sdk>]

# Package compiled Plugin into a .tar.zst archive
crustcomp plugin pack <plugin_dir> [--bin <path-to-binary>] [--out <file.tar.zst>]
```

## 2. Manifest Schemas

### `plugin.toml`

Every Plugin archive (`<name>-<version>.tar.zst`) contains `plugin.toml`, optional `defaults.toml`, and the executable binary at `entrypoint`:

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
provides = []
consumes = []
```

Pre-install compatibility gate enforced by `crustcomp plugin install`:
- `os` must match `"linux"`, `arch` must match `"x86_64"` (ADR-0005).
- `crustcomp_api` is a `semver` requirement matched against Core API version `0.1.0`.
- `ipc_proto` (`"<major>.<minor>"`) major version must match `IPC_PROTO_MAJOR` (`1`).
- Every entry in `dependencies` must already be installed or in the same Bundle transaction.

### `marketplace.toml`

A Marketplace directory, Git repo, or HTTP index publishes `marketplace.toml`:

```toml
[marketplace]
name = "official"
description = "Curated CrustComP Plugins"
# Optional 64-hex Ed25519 verifying key:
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

## 3. `crust-plugin-sdk` Runtime Contract

All production Rust code MUST forbid panics in non-test builds:

```rust
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
```

Key SDK primitives (`crust_plugin_sdk`):

- **`PluginContext`**:
  - `PluginContext::load(plugin_name)` / `PluginContext::load_with_root(root, plugin_name)` resolves `$CRUSTCOMP_ROOT` (default `~/.crustcomp`), merges the 6-layer TOML config (`plugins/<name>/defaults.toml` -> `etc/global.toml` -> `etc/plugins/<name>.toml` -> `Binding Profile`s -> `Station Binding` -> CLI `--set`), and maps `var/cache/inventory.rkyv` read-only via `MmapInventory` if present.
  - `ctx.config()` returns the resolved `ResolvedConfig` (`as_value()`, `deserialize::<T>()`, `tags()`).
  - `ctx.inventory()` returns `Option<&MmapInventory>`.
  - `ctx.cached_station_tags(network, station)` and `ctx.station_tags(&StationId)` expose generic station `tags`.
  - `ctx.reload()` re-resolves config layers and atomically remaps `inventory.rkyv`.
- **`PluginHooks`**:
  - `on_reload(&mut self, ctx: &PluginContext) -> Result<(), String>`
  - `on_assign_stations(&mut self, generation: u64, stations: &[String]) -> Result<(), String>`
  - `on_unassign_stations(&mut self, generation: u64, stations: &[String]) -> Result<(), String>`
  - `on_scope_filter(&mut self, rules: &[String]) -> Result<(), String>`
  - `allows_station(&self, rules: &[String], network: &str, station: &str, tags: &[String]) -> bool`
  - `on_shutdown(&mut self)`
- **`PluginRuntime`**:
  - `PluginRuntime::with_hooks(ctx, Box::new(hooks))` binds `$CRUSTCOMP_ROOT/var/run/<plugin>.sock` and services `ControlRequest` RPCs (`Ping`, `Health`, `Status`, `InventoryStats`, `Reload`, `AssignStations`, `UnassignStations`, `SetScope`, `VisibleStations`, `Shutdown`) plus `SIGTERM`/`SIGINT`.
  - `runtime.visible_stations()` intersects `Inventory` with active `assigned_stations` (when non-empty) and active `Scope` rules.
- **`ScopeFilter` / `ScopeProvider`**:
  - Built-in generic rules: `tag:<tag>`, `net:<NET>`, `station:<NET.STA>`, and `<NET.STA>` wildcards (`*`, `?`).
  - Replaceable via `runtime.with_scope_provider(...)` or `runtime.set_scope_provider(...)`.
- **`log_structured(level, plugin, msg)`**:
  - Emits structured JSON lines to stdout, captured by `crustcompd` into `var/log/<plugin>.log`.

## 4. IPC Protocol & Versioning (`crust-ipc`)

- Wire magic: `IPC_MAGIC = b"CRST"`.
- Protocol version constants: `IPC_PROTO_MAJOR = 1`, `IPC_PROTO_MINOR = 0`.
  - Major version mismatch fails fast (`IpcError::IncompatibleProtocol`).
  - Minor version differences within the same major version are backward compatible.
- Transports:
  - Control & low-rate events: Unix Domain Sockets (`var/run/<plugin>.sock`, `connect_uds` / `accept_uds`).
  - High-throughput waveforms: lock-free `mmap` ringbuffer (`shm://<path>`, `ShmRingWriter` / `ShmRingReader`).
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

# CrustComP

CrustComP is a modular, low-footprint seismological data acquisition, archiving, monitoring, and real-time processing platform written in Rust (Apache-2.0, Linux `x86_64`).

This repository (`kroniz-utab/crustcomp`) holds the agnostic **core platform** (`crustcomp` CLI and `crustcompd` **Supervisor**) and the **Plugin SDK** (`crates/crust-plugin-sdk` + shared core libraries). Functional **Plugins** (such as acquisition, archiving, monitoring, messaging, and processing services) live in separate **Marketplace** repositories and are installed selectively into `$CRUSTCOMP_ROOT/plugins/<name>/` (see [ADR-0009](docs/adr/0009-marketplace-plugin-distribution.md)).

## Install `crustcomp`

On Linux `x86_64`, run the public installer:

```bash
curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/development/install.sh | bash
```

To track the `stable` branch or install from a specific tag/source checkout:

```bash
# Install from the stable branch
curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/development/install.sh | bash -s -- --branch stable

# Force building from source (bootstraps minimal rustup if cargo is missing)
curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/development/install.sh | bash -s -- --from-source
```

Supported installer flags (`install.sh --help`):

- `--branch <name>` — Git branch to build from source (default: `development`)
- `--version <tag>` — Specific release tag to install
- `--from-source` — Skip release lookup and build `crustcomp` (`--release --locked`) from source
- `--source-dir <path>` — Build and install from an existing local checkout
- `--root <path>` — Target `$CRUSTCOMP_ROOT` directory (default: `~/.crustcomp`)
- `--bin-dir <path>` — Target directory for the `crustcomp` binary (default: `~/.local/bin`, or `/usr/local/bin` as root)
- `--no-init` — Skip running `crustcomp init`
- `--no-modify-path` — Do not update `~/.profile`, `~/.bashrc`, or `~/.zshrc`
- `--no-rustup` — Do not install Rust automatically when `cargo` is missing

Verify the installation:

```bash
crustcomp version
crustcomp help
```

## Using This Repository

### Workspace Layout

```text
crustcomp/
├── bins/crustcomp/            # `crustcomp` CLI, Marketplace installer, scaffolder, MCP server, and `crustcompd` Supervisor
├── crates/
│   ├── crust-config/          # `$CRUSTCOMP_ROOT` layout, 6-layer TOML config resolver, `/dev/shm` placement, SeisComP importer
│   ├── crust-inventory/       # StationXML, SC3ML, and Dataless SEED parsers + atomic `inventory.rkyv` & opt-in `inventory-responses.rkyv` mmap caches
│   ├── crust-ipc/             # Versioned UDS/TLS framing and lock-free `shm://` mmap ringbuffer
│   ├── crust-marketplace/     # Marketplace catalog syncing, SHA-256/Ed25519 verification, compat gate, `.tar.zst` unpacking
│   └── crust-plugin-sdk/      # Out-of-process Plugin runtime, control RPC (`reload`, `assign-stations`, `Scope`), `MmapInventory`, `open_response_inventory()`, `"event-store"` IPC (`TOPIC_EVENT`)
└── docs/
    ├── migration-from-seiscomp.md
    ├── PLAN.md
    ├── adr/
    └── research/
```

### Build & Test From Source

```bash
# Format, lint, and run the full workspace test suite
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Build and install the local binary directly with install.sh
./install.sh --source-dir .
```

### Core Platform Workflow

1. **Initialize `$CRUSTCOMP_ROOT`** (defaults to `~/.crustcomp`, overridable via `CRUSTCOMP_ROOT` or `--root <PATH>`):

   ```bash
   crustcomp init
   ```

2. **Add a Marketplace and install Plugins or Bundles:**

   ```bash
   crustcomp marketplace add <name> <dir-or-url>
   crustcomp marketplace list
   crustcomp marketplace update [name]

   crustcomp plugin search [query]
   crustcomp plugin install <plugin>@<marketplace>
   crustcomp plugin install --bundle <bundle>@<marketplace>
   crustcomp plugin list
   ```

   `crustcomp plugin install` (and `plugin upgrade`) verifies each archive's SHA-256 digest, its Ed25519 signature against the Marketplace's pinned `public_key` when configured, catalog-to-`plugin.toml` identity, and platform/API/IPC/dependency compatibility. Passing `--force` skips all of these checks (and overwrites an existing install); never use `--force` with archives or Marketplaces from an untrusted or possibly compromised source.

3. **Load Inventory and inspect resolved configuration:**

   Drop FDSN StationXML, SeisComP SC3ML, or Dataless SEED files into `$CRUSTCOMP_ROOT/etc/inventory/` and compile the shared `mmap` cache:

   ```bash
   crustcomp inventory sync [--with-responses]
   crustcomp inventory list [--station NET.STA] [--with-responses] [--json]
   crustcomp config show <plugin> [--station NET.STA] [--set key=value]
   ```

   By default, `crustcomp inventory sync` writes only lightweight `var/cache/inventory.rkyv`; pass `--with-responses` (or set `[inventory].sync_responses = true` in `etc/global.toml`) to also build the opt-in Tier 2 response cache (`var/cache/inventory-responses.rkyv`) for full response cascades and `restrictedStatus`.

   Configuration resolves in strict ascending precedence (`plugins/<name>/defaults.toml` -> `etc/global.toml` -> `etc/plugins/<name>.toml` -> `etc/bindings/profiles/<profile>.toml` -> `etc/bindings/stations/<NET>_<STA>.toml` -> `--set` CLI overrides).

   If you are migrating from an existing SeisComP deployment, see the [SeisComP Migration Guide](docs/migration-from-seiscomp.md) (`crustcomp import seiscomp <SEISCOMP_ROOT>`).

4. **Run and operate Plugins under `crustcompd`:**

   ```bash
   crustcomp enable <plugins...>
   crustcomp start [--foreground] [plugins...]
   crustcomp status [--json]
   crustcomp logs <plugin> [--lines 50]
   crustcomp reload [--json] [plugins...]
   crustcomp stop [plugins...]
   ```

   Shutdown grace timeouts default to `10s` and can be configured globally or per-Plugin via `[supervisor].stop_grace_timeout_secs` in `etc/global.toml`, `[supervisor.plugins.<name>].stop_grace_timeout_secs`, or `etc/plugins/<name>.toml`.

   For `systemd` deployments:

   ```bash
   crustcomp systemd generate [--user] [--out /etc/systemd/system]
   ```

5. **Scaffold and package new Plugins (SDK):**

   ```bash
   crustcomp plugin new <name> [--marketplace] [--sdk-path <path-to-crust-plugin-sdk>]
   crustcomp plugin pack <plugin-dir> [--bin <path>] [--out <archive.tar.zst>]
   ```

   AI-assisted Plugin authoring documentation and stdio MCP contract tools are also built in:

   ```bash
   crustcomp agent-pack show
   crustcomp mcp
   ```

## Documentation

- [Core Guides](docs/guides/README.md): Installation from zero, folder architecture, TOML configuration, SeisComP migration, and configuration recommendations
- [Migrating from SeisComP](docs/migration-from-seiscomp.md) — Converting `.cfg`, `etc/key/`, and `etc/inventory/` into CrustComP
- [Glossary](GLOSSARY.md) — Canonical domain terms (`Plugin`, `Marketplace`, `Bundle`, `Supervisor`, `Inventory`, `Station Binding`, `Binding Profile`, `Orchestrator`, `Assignment`, `Scope`)
- [Architecture & Roadmap](docs/PLAN.md) — Core workspace design and phased plan
- [Architectural Decision Records](docs/adr/) — Accepted design decisions (`0001`–`0011`)

# CrustComP

CrustComP is a modular, low-footprint seismological data acquisition, archiving, monitoring, and real-time processing platform written in Rust (Apache-2.0, Linux `x86_64`).

This repository (`kroniz-utab/crustcomp`) holds the agnostic **core platform** (`crustcomp` CLI and `crustcompd` **Supervisor**). The **Plugin SDK** crates are published on crates.io from [`kroniz-utab/crustcomp-sdk`](https://github.com/kroniz-utab/crustcomp-sdk) and consumed here through the `crustcomp-sdk` facade. Functional **Plugins** (such as acquisition, archiving, monitoring, messaging, and processing services) live in separate **Marketplace** repositories and are installed selectively into `$CRUSTCOMP_ROOT/plugins/<name>/` (see [ADR-0009](docs/adr/0009-marketplace-plugin-distribution.md)).

## Install `crustcomp`

On Linux `x86_64`, run the public installer:

```bash
curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/stable/install.sh | bash
```

This installs the binary of the newest [release](https://github.com/kroniz-utab/crustcomp/releases), only after its SHA-256 was verified (this needs `sha256sum`). If the release cannot be downloaded, the installer stops; it does not build from source on its own. For developers, to build from source:

```bash
# Build the development branch from source
curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/development/install.sh | bash -s -- --branch development

# Force building from source (bootstraps minimal rustup if cargo is missing)
curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/stable/install.sh | bash -s -- --from-source
```

Supported installer flags (`install.sh --help`):

- `--branch <name>` — Git branch to build from source (default: `stable`)
- `--version <tag>` — Specific release tag to install (with `--from-source`: build that tag)
- `--from-source` — Skip the release download and build `crustcomp` (`--release --locked`) from source
- `--source-dir <path>` — Build and install from an existing local checkout
- `--system` — Install as a system service (root, systemd); not with `--root` or `--bin-dir`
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
└── docs/
    ├── dependency-footprint.md
    ├── migration-from-seiscomp.md
    ├── PLAN.md
    ├── adr/
    └── research/
```

All Rust SDK dependencies resolve from crates.io through `crustcomp-sdk`. See [Dependency Footprint](docs/dependency-footprint.md) for the exact crate versions and where to file crate-level bug tickets.

### Build & Test From Source

```bash
# Format, lint, and run the full workspace test suite
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Build and install the local binary directly with install.sh
./install.sh --source-dir . --branch development
```

### Core Platform Workflow

1. **Initialize `$CRUSTCOMP_ROOT`** (`--root <PATH>` or `CRUSTCOMP_ROOT` chooses it; [lookup order](docs/guides/02-folder-architecture.md#1-resolving-crustcomp_root)):

   ```bash
   crustcomp init
   ```

2. **Install Plugins or Bundles:**

   ```bash
   crustcomp plugin search [query]
   crustcomp plugin install --bundle acquisition
   crustcomp plugin install <plugin>[@<marketplace>]
   crustcomp plugin upgrade <plugin>
   crustcomp plugin list
   ```

   `crustcomp init` registered the [official catalog](https://github.com/kroniz-utab/crustcomp-plugins) as `official`. To add a Plugin to it, see its [contribution guide](https://github.com/kroniz-utab/crustcomp-plugins/blob/main/CONTRIBUTING.md). You can also use your own catalog:

   ```bash
   crustcomp marketplace add <name> <dir-or-url>
   crustcomp marketplace list
   crustcomp marketplace update [name]
   ```

   `crustcomp plugin install` (and `plugin upgrade`) checks a Marketplace archive's SHA-256 digest, its Ed25519 signature against the Marketplace's pinned `public_key` when there is one, the match between catalog and `plugin.toml`, and platform, API, IPC and dependency compatibility. A Marketplace without a `public_key` is unsigned: `marketplace add`, `plugin install` and `plugin upgrade` print a warning.

   - `--force` overwrites an existing install (`install`) and skips the platform, API, IPC and dependency checks. It never skips the SHA-256, signature or catalog checks, and does not allow a downgrade. A local `.tar.zst` archive has no catalog, so it has no SHA-256 or signature check at all: install only archives you trust.
   - `--allow-downgrade` accepts a Marketplace version that is lower than the installed one, or cannot be compared with it (for example the old letter suffix `0.1.4b-nightly`). Local archives are not checked for this.
   - `http://`, `git://`, `git+http://` and `ftp://` sources and archive URLs are refused, except on loopback. `--allow-insecure` (on `marketplace add`, `marketplace update`, `plugin install` and `plugin upgrade`) accepts `http://` URLs and unencrypted Git sources, from a signed Marketplace only. A Marketplace already registered over such a URL must use that flag, or be removed and added again with an encrypted one.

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

   The Plugin contract is a valid `plugin.toml`, matching API and IPC versions, and an answer to `Health` on the control socket; `crustcomp-sdk` is the official way to meet it, but any language may be used. A wrong manifest or version is refused at install. A Plugin that never answers `Health` keeps running, but `status` reports it. The contract covers compatibility, not safety: a Plugin that meets it can still do harm.

   Shutdown grace timeouts default to `10s` and can be configured globally or per-Plugin via `[supervisor].stop_grace_timeout_secs` in `etc/global.toml`, `[supervisor.plugins.<name>].stop_grace_timeout_secs`, or `etc/plugins/<name>.toml`.

   For `systemd` deployments:

   ```bash
   crustcomp systemd generate [--user] [--out /etc/systemd/system]
   ```

   For a system service, the installer creates the unprivileged user `crustcomp`, `/var/lib/crustcomp` and the unit, and starts nothing:

   ```bash
   curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/stable/install.sh | sudo bash -s -- --system
   ```

   See [Setting Up `systemd`](docs/guides/01-installation.md#6-setting-up-systemd-for-crustcompd-optional).

5. **Scaffold and package new Plugins (SDK):**

   ```bash
   crustcomp plugin new <name> [--marketplace] [--sdk-path <path-to-crustcomp-sdk>]
   crustcomp plugin pack <plugin-dir> [--bin <path>] [--out <archive.tar.zst>]
   ```

   `plugin pack` needs a `LICENSE` in the Plugin directory, or `--license <file>`. It also packs `NOTICE` and `THIRD-PARTY-LICENSES.txt` when they are there.

   AI-assisted Plugin authoring documentation and stdio MCP contract tools are also built in:

   ```bash
   crustcomp agent-pack show
   crustcomp mcp
   ```

## Contributing

Bug reports, ideas, documentation and code are welcome. Start with [CONTRIBUTING.md](CONTRIBUTING.md); issues labelled [`good first issue`](https://github.com/kroniz-utab/crustcomp/labels/good%20first%20issue) and [`help wanted`](https://github.com/kroniz-utab/crustcomp/labels/help%20wanted) are open to anyone. This project follows a [Code of Conduct](CODE_OF_CONDUCT.md).

Report security problems privately, as described in [SECURITY.md](SECURITY.md).

## License

[Apache-2.0](LICENSE).

## Documentation

- [Core Guides](docs/guides/README.md): Installation from zero, folder architecture, TOML configuration, SeisComP migration, and configuration recommendations
- [Migrating from SeisComP](docs/migration-from-seiscomp.md) — Converting `.cfg`, `etc/key/`, and `etc/inventory/` into CrustComP
- [Changelog](CHANGELOG.md) — What changed in each release
- [Dependency Footprint](docs/dependency-footprint.md) — crates.io SDK dependency source map and crate-level bug ticket routing
- [Glossary](GLOSSARY.md) — Canonical domain terms (`Plugin`, `Marketplace`, `Bundle`, `Supervisor`, `Inventory`, `Station Binding`, `Binding Profile`, `Orchestrator`, `Assignment`, `Scope`)
- [Architecture & Roadmap](docs/PLAN.md) — Core workspace design and phased plan
- [Architectural Decision Records](docs/adr/) — Accepted design decisions (`0001`–`0012`), such as the event store contract ([ADR-0011](docs/adr/0011-canonical-event-store-ipc-contract.md))

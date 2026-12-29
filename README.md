<div align="center">

<h1><img src="waveform.svg" alt="CrustComP" width="100%"></h1>

**Run a seismic network on Linux with Rust plugins for SeedLink acquisition, miniSEED archiving, station monitoring and FDSN web services.**

[![Latest release](https://img.shields.io/github/v/release/kroniz-utab/crustcomp?style=flat-square&color=4de3ba)](https://github.com/kroniz-utab/crustcomp/releases/latest) ![Platform](https://img.shields.io/badge/Linux-x86__64-334155?style=flat-square)

**[Quick start](#quick-start)** · **[Choose your plugins](#choose-your-plugins)** · **[Station inventory](#station-inventory)** · **[Build a plugin](#build-a-plugin)** · **[Resources](#resources)**

</div>

## Quick start

CrustComP runs each plugin in its own process. Use the `crustcomp` CLI to configure your node and `crustcompd` to supervise it. Start with a single station feed or collect data from several networks on one host.

On **Linux x86_64**, install the latest binary and start an acquisition node as your regular user.

```bash
curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/stable/install.sh | bash
export PATH="$HOME/.local/bin:$PATH"
crustcomp plugin install --bundle acquisition
crustcomp enable seedcrust crustarc crust-watcher
crustcomp start
crustcomp status
```

Look for three running plugins. A healthy node can still have **zero stations**. Configure an upstream source in [SeedCrust](https://github.com/kroniz-utab/seedcrust), then check which streams have arrived.

```bash
curl -fsS http://127.0.0.1:18080/api/v1/streams
```

The installer verifies the release with `sha256sum`, initializes `~/.crustcomp` and registers the [official catalog](https://github.com/kroniz-utab/crustcomp-plugins). If the download fails, installation stops. See the [installation guide](docs/guides/01-installation.md) for systemd, custom roots and source builds.

## Choose your plugins

| What do you need? | Plugin | What it does |
|---|---|---|
| Receive and distribute waveforms | `seedcrust` | Serves SeedLink 3.1 and 4.0 from a persistent ring buffer |
| Keep a local archive | `crustarc` | Writes miniSEED records to SDS, BUD or custom layouts |
| Spot a late station | `crust-watcher` | Reports latency and gaps through JSON and optional Prometheus metrics |
| Serve data to researchers | `crust-fdsnws` | Exposes FDSN dataselect, station, availability and event services |
| Connect WIN digitizers | [WinCrust](https://github.com/kroniz-utab/wincrust) | Feeds UDP or MQTT telemetry into `seedcrust` |

The `full` bundle includes the first four plugins. Install `wincrust` separately after `seedcrust`.

## Station inventory

Place **StationXML**, **SC3ML** or **dataless SEED** files in `$CRUSTCOMP_ROOT/etc/inventory/` (by default `~/.crustcomp/etc/inventory/`). Include instrument responses when you need the full response chain.

```bash
crustcomp inventory sync --with-responses
crustcomp inventory list
crustcomp config show seedcrust
```

Moving an existing network? The [operator guides](docs/guides/README.md) cover migration, station bindings and configuration precedence.

<details>
<summary><strong>Installer options and marketplace verification</strong></summary>

Supported installer flags (`install.sh --help`):

- `--branch <name>` — Git branch to build from source (default: `stable`)
- `--version <tag>` — Specific release tag to install (with `--from-source`: build that tag)
- `--from-source` — Skip the release download and build `crustcomp` (`--release --locked`) from source
- `--source-dir <path>` — Build and install from an existing local checkout
- `--system` — Install as a system service (root, systemd). Incompatible with `--root` or `--bin-dir`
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

`crustcomp plugin install` (and `plugin upgrade`) checks a Marketplace archive's SHA-256 digest, its Ed25519 signature against the Marketplace's pinned `public_key` when there is one, the match between catalog and `plugin.toml`, and platform, API, IPC and dependency compatibility. A Marketplace without a `public_key` is unsigned: `marketplace add`, `plugin install` and `plugin upgrade` print a warning.

- `--force` overwrites an existing install (`install`) and skips the platform, API, IPC and dependency checks. It never skips the SHA-256, signature or catalog checks, and does not allow a downgrade. A local `.tar.zst` archive has no catalog, so it has no SHA-256 or signature check at all: install only archives you trust.
- `--allow-downgrade` accepts a Marketplace version that is lower than the installed one, or cannot be compared with it (for example the old letter suffix `0.1.4b-nightly`). Local archives are not checked for this.
- `http://`, `git://`, `git+http://` and `ftp://` sources and archive URLs are refused, except on loopback. `--allow-insecure` (on `marketplace add`, `marketplace update`, `plugin install` and `plugin upgrade`) accepts `http://` URLs and unencrypted Git sources, from a signed Marketplace only. A Marketplace already registered over such a URL must use that flag, or be removed and added again with an encrypted one.
</details>

## Build a plugin

Start with the [Rust SDK](https://github.com/kroniz-utab/crustcomp-sdk). Generate a project, inspect the plugin contract and test your changes.

```bash
crustcomp plugin new station-alerts
crustcomp agent-pack show
crustcomp plugin pack --help
```

Include a `LICENSE` when packaging. Follow the [catalog contribution guide](https://github.com/kroniz-utab/crustcomp-plugins/blob/main/CONTRIBUTING.md) to publish your plugin.

## Resources

- [Configuration](docs/guides/03-toml-configuration.md) · [Directory layout](docs/guides/02-folder-architecture.md) · [Glossary](GLOSSARY.md)
- [Architecture](docs/PLAN.md) · [ADR-0011 on event storage](docs/adr/0011-canonical-event-store-ipc-contract.md) · [SDK dependencies](docs/dependency-footprint.md)
- [Contributing](CONTRIBUTING.md) · [Code of conduct](CODE_OF_CONDUCT.md) · [Report a security issue privately](SECURITY.md)
- [Changelog](CHANGELOG.md) · [Apache 2.0 license](LICENSE)

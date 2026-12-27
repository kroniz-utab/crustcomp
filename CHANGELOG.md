# Changelog

Every release has one entry here, and that entry becomes the message of its GitHub release. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/).

Use only the headings an entry needs, in this order: **Breaking**, **Added**, **Changed**, **Fixed**, **Security**, **Known limitations**. Write for operators: what changes for them, and what they must do.

## [0.1.0]

First stable release of the CrustComP core platform: the `crustcomp` CLI and the `crustcompd` Supervisor.

### Added

- **Supervisor:** starts enabled Plugins in dependency order, checks their health, restarts crashed Plugins with a growing delay, and stops them cleanly.
- **Plugin contract:** a valid `plugin.toml`, matching API and IPC versions, and an answer to `Health`. A Plugin that never answers keeps running, and `crustcomp status` and its log report it. The contract covers compatibility, not safety.
- **Marketplaces:** register a catalog from HTTPS, Git or a local directory, then install, upgrade and remove single Plugins or Bundles.
- **Configuration:** layered TOML with global, per-Plugin, Binding Profile and Station Binding settings. `crustcomp config show` prints the resolved result, and `crustcomp reload` applies changes without a restart where the Plugin supports it.
- **Inventory:** reads StationXML, SC3ML and Dataless SEED into one shared cache, with an optional cache for full instrument responses.
- **SeisComP migration:** `crustcomp import seiscomp` converts configuration, bindings and Inventory without changing the SeisComP installation.
- **Deployment:** a static binary for Linux `x86_64`, a one-line installer, and `crustcomp systemd generate`.
- **Plugin authoring:** `crustcomp plugin new` and `plugin pack`, the `crustcomp-sdk` crate on crates.io, and a built-in MCP server with the Plugin contract.

### Security

- Plugin archives are checked against their SHA-256 digest, and against an Ed25519 signature when the Marketplace publishes a key. The key is pinned when the Marketplace is added.
- HTTPS downloads never follow a redirect to plain HTTP.

### Known limitations

- Linux `x86_64` only.
- Plugin logs are not rotated by CrustComP.
- The generated system service runs as root.

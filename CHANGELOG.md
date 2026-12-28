# Changelog

Every release has one entry here, and that entry becomes the message of its GitHub release. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/).

Use only the headings an entry needs, in this order: **Breaking**, **Added**, **Changed**, **Fixed**, **Security**, **Known limitations**. Write for operators: what changes for them, and what they must do.

## [0.1.0]

First stable release of the CrustComP core platform: the `crustcomp` CLI and the `crustcompd` Supervisor.

### Added

- Plugin archives carry `LICENSE`, `NOTICE` and `THIRD-PARTY-LICENSES.txt`. `crustcomp plugin pack` now refuses a Plugin without a `LICENSE`: add the file to the Plugin directory or pass `--license <file>`.
- Release archives include `NOTICE` and third-party license texts. The installer keeps them beside each prebuilt binary as `crustcomp.THIRD-PARTY-LICENSES.txt`.
- **Supervisor:** starts enabled Plugins in dependency order, checks their health, restarts crashed Plugins with a growing delay, and stops them cleanly.
- **Plugin contract:** a valid `plugin.toml`, matching API and IPC versions, and an answer to `Health`. A Plugin that never answers keeps running, and `crustcomp status` and its log report it. The contract covers compatibility, not safety.
- **Marketplaces:** register a catalog from HTTPS, Git or a local directory, then install, upgrade and remove single Plugins or Bundles.
- **Configuration:** layered TOML with global, per-Plugin, Binding Profile and Station Binding settings. `crustcomp config show` prints the resolved result, and `crustcomp reload` applies changes without a restart where the Plugin supports it.
- **Inventory:** reads StationXML, SC3ML and Dataless SEED into one shared cache, with an optional cache for full instrument responses.
- **SeisComP migration:** `crustcomp import seiscomp` converts configuration, bindings and Inventory without changing the SeisComP installation.
- **Root directory:** `--root`, `CRUSTCOMP_ROOT`, an existing `~/.crustcomp`, an existing `/var/lib/crustcomp`, else `~/.crustcomp`.
- **Root owner check:** a command that changes the root is refused unless run by the user who owns it, `root` included; `start --foreground` is exempt.
- **Deployment:** a static binary for Linux `x86_64`, a one-line installer that installs the latest stable release only after verifying its SHA-256, and `crustcomp systemd generate`.
- **System service install:** `install.sh --system` creates the user `crustcomp`, `/var/lib/crustcomp`, `/usr/local/bin/crustcomp` and the systemd unit, and starts nothing. Running it again upgrades and keeps the configuration.
- **Installer:** refuses a root directory that belongs to another user before it replaces any binary.
- **Upgrade:** `plugin upgrade` of a running Plugin says that it still runs the old version, and how to restart it.
- **Uninstall:** `crustcomp stop --remove-shm` removes the shared memory directory of this root in `/dev/shm`.
- **Plugin authoring:** `crustcomp plugin new` and `plugin pack`, the `crustcomp-sdk` crate on crates.io, and a built-in MCP server with the Plugin contract. `plugin pack` refuses a version that is not SemVer, and writes archives with the usual file mode (the umask applies), so that the service user can read a local Marketplace.

### Security

- The generated system service runs as the unprivileged user `crustcomp` (created by `install.sh --system`), with `NoNewPrivileges` and `ProtectSystem=full`. The `--user` service sets `NoNewPrivileges`. `systemd generate` warns when the binary is writable by anyone but root.
- Plugin archives are checked against their SHA-256 digest, and against an Ed25519 signature when the Marketplace publishes a key. The key is pinned when the Marketplace is added.
- HTTPS downloads never follow a redirect to plain HTTP.
- Unencrypted sources and archive URLs are refused, except on loopback; `--allow-insecure` accepts them from a signed Marketplace only.
- `plugin install` and `plugin upgrade` refuse a lower or incomparable Plugin version without `--allow-downgrade`.
- `--force` never skips the SHA-256, signature or catalog checks of a Marketplace.
- Adding, installing or upgrading from an unsigned Marketplace prints a warning.

### Known limitations

- Linux `x86_64` only.
- The system service is tested in containers with a stand-in for `systemctl`, not yet on a host that runs systemd.
- Plugin logs are not rotated by CrustComP; the installation guide has a `logrotate` example.

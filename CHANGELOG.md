# Changelog

Every release has one entry here, and that entry becomes the message of its GitHub release. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/).

Use only the headings an entry needs, in this order: **Breaking**, **Added**, **Changed**, **Fixed**, **Security**, **Known limitations**. Write for operators: what changes for them, and what they must do.

## [0.1.0]

First stable release of the CrustComP core platform: the `crustcomp` CLI and the `crustcompd` Supervisor. CrustComP runs seismic data services as separate Plugins, which you install from a catalog.

Install, then add Plugins:

```bash
curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/stable/install.sh | bash
crustcomp plugin search
crustcomp plugin install --bundle acquisition
```

**Coming from a 0.1.x nightly:** run the installer again. A Plugin whose nightly version is higher than, or cannot be compared with, the released one needs this once:

```bash
crustcomp plugin upgrade <plugin>@<marketplace> --allow-downgrade
crustcomp stop <plugin> && crustcomp start <plugin>
```

A node that already has Marketplaces adds the official catalog once: `crustcomp marketplace add official https://raw.githubusercontent.com/kroniz-utab/crustcomp-plugins/main`

### Added

- Plugin archives carry `LICENSE`, and `NOTICE` and `THIRD-PARTY-LICENSES.txt` when the Plugin has them. `crustcomp plugin pack` now refuses a Plugin without a `LICENSE`: add the file to the Plugin directory or pass `--license <file>`.
- Release archives include `NOTICE` and third-party license texts. The installer keeps the third-party texts beside each prebuilt binary as `crustcomp.THIRD-PARTY-LICENSES.txt`.
- **Supervisor:** starts enabled Plugins in dependency order, checks their health, restarts crashed Plugins with a growing delay, and stops them cleanly.
- **Plugin contract:** a valid `plugin.toml`, matching API and IPC versions, and an answer to `Health`. A Plugin that never answers keeps running, and `crustcomp status` and its log report it. The contract covers compatibility, not safety.
- **Marketplaces:** register a catalog from HTTPS, Git or a local directory, then install, upgrade and remove single Plugins, or install a Bundle of them. A local path is stored as an absolute path, and a Marketplace name cannot end in `.tar.zst`. A node from a nightly that added a relative path adds that Marketplace again.
- **Official catalog:** `crustcomp init` registers [crustcomp-plugins](https://github.com/kroniz-utab/crustcomp-plugins) as the Marketplace `official`, without network access. `plugin search`, `install` and `upgrade` refresh catalogs first and use the last copy, with a warning, when one cannot be reached.
- **Short names:** `plugin install <plugin>`, `plugin install --bundle <bundle>` and `plugin upgrade <plugin>` work without `@<marketplace>`.
- **Configuration:** layered TOML with global, per-Plugin, Binding Profile and Station Binding settings. `crustcomp config show` prints the resolved result, and `crustcomp reload` applies changes without a restart where the Plugin supports it.
- **Inventory:** reads StationXML, SC3ML and Dataless SEED into one shared cache, with an optional cache for full instrument responses.
- **SeisComP migration:** `crustcomp import seiscomp` converts configuration, bindings and Inventory without changing the SeisComP installation.
- **Root directory:** `--root`, `CRUSTCOMP_ROOT`, an existing `~/.crustcomp`, an existing `/var/lib/crustcomp`, else `~/.crustcomp`.
- **Root owner check:** a command that changes the root is refused unless run by the user who owns it, `root` included; `start --foreground` is exempt.
- **Deployment:** a static binary for Linux `x86_64`, a one-line installer that installs the binary of the newest release only after verifying its SHA-256, also where `HOME` is not set (cloud-init), and `crustcomp systemd generate`. When a release cannot be downloaded the installer stops and names `--from-source`; it does not start a source build on its own.
- **System service install:** `install.sh --system` creates the user `crustcomp`, `/var/lib/crustcomp`, `/usr/local/bin/crustcomp` and the systemd unit, and starts nothing. Running it again upgrades and keeps the configuration.
- **Installer:** refuses a root directory that belongs to another user before it replaces any binary.
- **Upgrade:** `plugin upgrade` of a running Plugin says that it still runs the old version, and how to restart it.
- **Plugin authoring:** `crustcomp plugin new` and `plugin pack`, the `crustcomp-sdk` crate on crates.io, and a built-in MCP server with the Plugin contract. `plugin pack` refuses a version that is not SemVer, and writes archives with the usual file mode (the umask applies), so that the service user can read a local Marketplace.

### Security

- The generated system service runs as the unprivileged user `crustcomp` (created by `install.sh --system`), with `NoNewPrivileges` and `ProtectSystem=full`. The `--user` service sets `NoNewPrivileges`. `systemd generate` warns when the binary is writable by anyone but root.
- Plugin archives from a Marketplace are checked against their SHA-256 digest, and against an Ed25519 signature when the Marketplace publishes a key. The key is pinned when the Marketplace is added.
- HTTPS downloads never follow a redirect to plain HTTP.
- Unencrypted sources and archive URLs are refused, except on loopback; `--allow-insecure` accepts them from a signed Marketplace only.
- `plugin install` and `plugin upgrade` from a Marketplace refuse a lower or incomparable Plugin version without `--allow-downgrade`. A local archive has no catalog, so it gets neither this check nor a checksum or signature check.
- `--force` never skips the SHA-256, signature or catalog checks of a Marketplace.
- Adding, installing or upgrading from an unsigned Marketplace prints a warning.

### Known limitations

- Linux `x86_64` only.
- Plugin logs are not rotated by CrustComP; the installation guide has a `logrotate` example.
